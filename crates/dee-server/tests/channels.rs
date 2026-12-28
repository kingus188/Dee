use reqwest::{Client, RequestBuilder, Response};
use serde_json::{Value, json};
use std::{env, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
    time::timeout,
};
use uuid::Uuid;

#[path = "channels/mail.rs"]
mod mail;
#[path = "channels/model.rs"]
mod model;
#[path = "channels/teams.rs"]
mod teams;
#[path = "channels/wechat.rs"]
mod wechat;

mod support;

struct Server {
    child: Child,
    client: Client,
    origin: String,
    password: String,
}

impl Server {
    async fn start(dir: &Path, password: &str, vars: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dee-server"));
        cmd.env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .env("NODE_ENV", "test")
            .env("DATA_DIR", dir)
            .env("DATABASE_URL", "sqlite")
            .env("PORT", "0")
            .env("DEMO_PASSWORD", password)
            .env("PI_OFFLINE", "1")
            .env("NOTIFY_MODE", "off")
            .envs(vars.iter().copied())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        if let Some(bin) = support::codex_bin() {
            cmd.env("DEE_CODEX_BIN", bin);
        }
        let mut child = cmd.spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let line = timeout(Duration::from_secs(10), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .expect("dee-server exited before listening");
        let addr: std::net::SocketAddr = line
            .strip_prefix("Dee listening on http://")
            .unwrap()
            .parse()
            .unwrap();
        assert!(addr.ip().is_loopback() || addr.ip().is_unspecified());
        Self {
            child,
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap(),
            origin: format!("http://127.0.0.1:{}", addr.port()),
            password: password.to_owned(),
        }
    }

    fn auth(&self, request: RequestBuilder) -> RequestBuilder {
        if self.password.is_empty() {
            request
        } else {
            request.basic_auth("demo", Some(&self.password))
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin)
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.auth(self.client.get(self.url(path)))
    }

    fn post(&self, path: &str, body: &Value) -> RequestBuilder {
        self.auth(self.client.post(self.url(path))).json(body)
    }

    async fn stop(mut self) {
        self.child.kill().await.unwrap();
    }
}

async fn response(request: RequestBuilder, status: u16) -> Response {
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), status, "{}", response.url());
    response
}

async fn body(request: RequestBuilder, status: u16) -> Value {
    response(request, status).await.json().await.unwrap()
}

async fn listen(router: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}
