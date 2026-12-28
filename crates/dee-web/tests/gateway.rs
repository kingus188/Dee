use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::Request,
    http::{request::Builder, response::Response},
};
use hyper::{body::Body as _, client::conn::http1, upgrade};
use hyper_util::rt::TokioIo;
use std::{
    fs,
    future::poll_fn,
    io::{BufRead, BufReader},
    net::SocketAddr,
    pin::Pin,
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    time::timeout,
};
use tokio_util::io::ReaderStream;

const LIMIT: Duration = Duration::from_secs(10);
// RFC 6455, section 1.3. Check the challenge and response independently.
const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

struct Web {
    child: Child,
    addr: SocketAddr,
    temp: tempfile::TempDir,
}

impl Drop for Web {
    fn drop(&mut self) {
        if self.child.try_wait().unwrap().is_none() {
            self.child.kill().unwrap();
            self.child.wait().unwrap();
        }
    }
}

impl Web {
    fn start(api: SocketAddr, host: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dist = temp.path().join("dist");
        fs::create_dir(&dist).unwrap();
        fs::write(dist.join("index.html"), "<title>Independent web</title>").unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_dee-web"))
            .env_clear()
            .env("WEB_HOST", host)
            .env("WEB_PORT", "0")
            .env("API_ORIGIN", format!("http://{api}"))
            .env("DEE_WEB_DIST", dist)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut web = Self {
            child,
            addr: "127.0.0.1:0".parse().unwrap(),
            temp,
        };
        let stdout = web.child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(stdout).read_line(&mut line).unwrap();
            tx.send(line).unwrap();
        });
        let line = rx.recv_timeout(LIMIT).expect("gateway startup timed out");
        let port = line
            .trim()
            .strip_prefix(&format!("Web listening on http://{host}:"))
            .expect(&line);
        web.addr.set_port(port.parse().unwrap());
        web
    }

    fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    async fn send(&self, builder: Builder, body: Body) -> Response<Body> {
        timeout(LIMIT, async {
            let mut request = builder.body(body).unwrap();
            request
                .headers_mut()
                .entry("host")
                .or_insert(self.addr.to_string().parse().unwrap());
            let socket = TcpStream::connect(self.addr).await.unwrap();
            let (mut sender, connection) = http1::handshake(TokioIo::new(socket)).await.unwrap();
            tokio::spawn(connection.with_upgrades());
            sender.send_request(request).await.unwrap().map(Body::new)
        })
        .await
        .expect("gateway response timed out")
    }

    async fn request(&self, builder: Builder) -> Response<Body> {
        self.send(builder, Body::empty()).await
    }

    async fn websocket(&self, origin: Option<&str>) -> Response<Body> {
        let mut builder = Request::get("/api/socket")
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", KEY)
            .header("cookie", "session=ws-test");
        if let Some(value) = origin {
            builder = builder.header("origin", value);
        }
        self.request(builder).await
    }

    async fn stop(&mut self) {
        #[cfg(unix)]
        assert!(
            Command::new("kill")
                .args(["-TERM", &self.child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        #[cfg(not(unix))]
        self.child.kill().unwrap();
        timeout(LIMIT, async {
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    assert!(!cfg!(unix) || status.success(), "{status}");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("gateway shutdown timed out");
    }
}

async fn bytes(response: Response<Body>) -> Bytes {
    timeout(LIMIT, to_bytes(response.into_body(), 512 * 1024))
        .await
        .unwrap()
        .unwrap()
}

// Record requests at the API boundary, including any that should have been rejected.
async fn api() -> (SocketAddr, mpsc::UnboundedReceiver<Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    let app = Router::new().fallback(move |mut req: Request| async move {
        let response = match req.uri().path() {
            "/api/socket" => Response::builder()
                .status(101)
                .header("connection", "Upgrade")
                .header("upgrade", "websocket")
                .header("sec-websocket-accept", ACCEPT)
                .body(Body::empty()),
            "/api/upload" | "/api/stream" => Response::builder()
                .header("content-type", "application/octet-stream")
                .header("content-disposition", "attachment; filename=payload.bin")
                .header("content-security-policy", "default-src 'none'")
                .header("x-content-type-options", "nosniff")
                .header("set-cookie", "session=one; HttpOnly")
                .header("set-cookie", "other=two; HttpOnly")
                .body(std::mem::take(req.body_mut())),
            _ => Response::builder().body(Body::from("ok")),
        };
        tx.send(req).unwrap();
        response.unwrap()
    });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, rx)
}

#[tokio::test]
async fn versioned_entry_and_chunks_are_immutable_but_spa_pages_revalidate() {
    let (api, _seen) = api().await;
    let web = Web::start(api, "127.0.0.1");
    let assets = web.temp.path().join("dist/assets");
    fs::create_dir(&assets).unwrap();
    for file in ["app-ABCDEFGH.js", "chunk-12345678.js"] {
        fs::write(assets.join(file), file).unwrap();
        let response = web.request(Request::get(format!("/assets/{file}"))).await;
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers()["cache-control"],
            "private, max-age=31536000, immutable"
        );
        assert_eq!(bytes(response).await, file);
    }
    for path in ["/", "/conversation/123"] {
        let response = web.request(Request::get(path)).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["cache-control"], "private, no-cache");
        assert_eq!(
            response.headers()["content-type"],
            "text/html; charset=utf-8"
        );
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert_eq!(bytes(response).await, "<title>Independent web</title>");
    }
}

#[tokio::test]
async fn standalone_serves_images_and_blocks_sources_and_root_escapes() {
    let (api, _seen) = api().await;
    let web = Web::start(api, "127.0.0.1");
    let dist = web.temp.path().join("dist");
    for (file, mime, content) in [
        ("icon.svg", "image/svg+xml", b"<svg></svg>".as_slice()),
        ("pixel.png", "image/png", b"\x89PNG"),
    ] {
        fs::write(dist.join(file), content).unwrap();
        let response = web.request(Request::get(format!("/{file}"))).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], mime);
        assert_eq!(bytes(response).await, content);
    }
    let head = web.request(Request::head("/icon.svg")).await;
    assert_eq!(head.status(), 200);
    assert_eq!(head.headers()["content-length"], "11");
    assert!(bytes(head).await.is_empty());
    assert_eq!(web.request(Request::get("/missing.js")).await.status(), 404);
    for file in [
        "app.js.map",
        "source.ts",
        "types.d.ts",
        "cache.tsbuildinfo",
        ".private.json",
    ] {
        fs::write(dist.join(file), "private-source").unwrap();
        let response = web.request(Request::get(format!("/{file}"))).await;
        assert_eq!(response.status(), 404, "{file}");
        assert_eq!(bytes(response).await, "Not found");
    }
    fs::write(web.temp.path().join("secret.txt"), "outside-secret").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../secret.txt", dist.join("escape.txt")).unwrap();
        std::os::unix::fs::symlink("..", dist.join("escape-dir")).unwrap();
    }
    for path in [
        "/../secret.txt",
        "/%2e%2e/secret.txt",
        "/%2e%2e%5csecret.txt",
        "/%00.txt",
        #[cfg(unix)]
        "/escape.txt",
        #[cfg(unix)]
        "/escape-dir/secret.txt",
    ] {
        let response = web.request(Request::get(path)).await;
        assert_eq!(response.status(), 403, "{path}");
        assert_eq!(bytes(response).await, "Forbidden");
    }
    for path in [
        "/%E0%A4%A",
        "//evil.test/api/info",
        "http://evil.test/api/info",
    ] {
        assert_eq!(
            web.request(Request::get(path)).await.status(),
            400,
            "{path}"
        );
    }
}

#[tokio::test]
async fn chunked_binary_upload_preserves_auth_and_download_headers() {
    let (api, mut seen) = api().await;
    let web = Web::start(api, "127.0.0.1");
    let request = Request::post("/api/upload?filename=x")
        .header("origin", web.origin())
        .header("authorization", "Bearer local-test")
        .header("cookie", "session=local-test")
        .header("x-forwarded-host", "evil.test");
    let size = 128 * 1024;
    let payload = [vec![7; size], vec![9; size]].concat();
    let stream = ReaderStream::with_capacity(std::io::Cursor::new(payload.clone()), size);
    let response = web.send(request, Body::from_stream(stream)).await;
    assert_eq!(response.status(), 200);
    let headers = response.headers();
    assert_eq!(headers["content-type"], "application/octet-stream");
    assert_eq!(headers["content-security-policy"], "default-src 'none'");
    assert_eq!(
        headers["content-disposition"],
        "attachment; filename=payload.bin"
    );
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(
        headers.get_all("set-cookie").iter().collect::<Vec<_>>(),
        ["session=one; HttpOnly", "other=two; HttpOnly"]
    );
    assert_eq!(bytes(response).await, payload);
    let req = seen.try_recv().unwrap();
    assert_eq!(req.method(), "POST");
    assert_eq!(req.uri(), "/api/upload?filename=x");
    let headers = req.headers();
    assert_eq!(headers["origin"], format!("http://{api}"));
    assert_eq!(headers["host"], api.to_string());
    assert_eq!(headers["authorization"], "Bearer local-test");
    assert_eq!(headers["cookie"], "session=local-test");
    assert!(!headers.contains_key("x-forwarded-host"));
}

#[tokio::test]
async fn chunked_echo_reaches_client_before_upload_finishes() {
    let (api, _seen) = api().await;
    let web = Web::start(api, "127.0.0.1");
    let (mut writer, reader) = tokio::io::duplex(32);
    writer.write_all(b"first").await.unwrap();
    let request = Request::post("/api/stream").header("origin", web.origin());
    let mut response = web
        .send(request, Body::from_stream(ReaderStream::new(reader)))
        .await;
    assert_eq!(response.status(), 200);
    let mut first = Vec::new();
    timeout(LIMIT, async {
        while first.len() < 5 {
            let frame = poll_fn(|cx| Pin::new(response.body_mut()).poll_frame(cx))
                .await
                .unwrap()
                .unwrap();
            first.extend_from_slice(frame.data_ref().unwrap());
        }
    })
    .await
    .expect("first echo must arrive while the upload is open");
    assert_eq!(first, b"first");
    writer.write_all(b"last").await.unwrap();
    drop(writer);
    assert_eq!(bytes(response).await, "last");
}

#[tokio::test]
async fn origin_check_precedes_rewrite_and_accepts_mapped_ports_and_https() {
    let (api, mut seen) = api().await;
    let web = Web::start(api, "0.0.0.0");
    let origin = web.origin();
    for bad in [
        "http://evil.test",
        "null",
        &format!("{origin}/"),
        &format!("{origin}?x=1"),
        &format!("{origin}#x"),
        &format!("http://user@{}", web.addr),
        "file://local",
    ] {
        let response = web
            .request(Request::post("/api/change").header("origin", bad))
            .await;
        assert_eq!(response.status(), 403, "{bad}");
    }
    for builder in [
        Request::post("/api/change"),
        Request::get("/api/info").header("origin", "http://evil.test"),
        Request::post("/api/change")
            .header("origin", origin)
            .header("host", "other.test:3300"),
        Request::get("/api/info").header("sec-fetch-site", "cross-site"),
    ] {
        assert_eq!(web.request(builder).await.status(), 403);
    }
    assert!(seen.is_empty());
    for builder in [
        Request::post("/api/change")
            .header("host", "localhost:3300")
            .header("origin", "http://localhost:3300"),
        Request::post("/api/change")
            .header("host", "app.example:443")
            .header("origin", "https://app.example")
            .header("x-forwarded-proto", "https"),
    ] {
        assert_eq!(web.request(builder).await.status(), 200);
        let req = seen.try_recv().unwrap();
        assert_eq!(req.headers()["origin"], format!("http://{api}"));
        assert!(!req.headers().contains_key("x-forwarded-proto"));
    }
    assert_eq!(web.request(Request::get("/api/info")).await.status(), 200);
    assert!(!seen.try_recv().unwrap().headers().contains_key("origin"));
}

#[tokio::test]
async fn offline_api_returns_generic_502_for_http_and_websocket_while_spa_works() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let web = Web::start(listener.local_addr().unwrap(), "127.0.0.1");
    drop(listener);
    let response = web.request(Request::get("/api/info")).await;
    assert_eq!(response.status(), 502);
    assert_eq!(bytes(response).await, "API unavailable");
    assert_eq!(web.request(Request::get("/")).await.status(), 200);
    assert_eq!(web.websocket(Some(&web.origin())).await.status(), 502);
}

#[tokio::test]
async fn websocket_checks_origin_relays_masked_frames_and_closes_on_shutdown() {
    let (api, mut seen) = api().await;
    let mut web = Web::start(api, "127.0.0.1");
    for bad in [Some("http://evil.test"), Some("null"), None] {
        assert_eq!(web.websocket(bad).await.status(), 403);
    }
    assert!(seen.is_empty());
    let mut response = web.websocket(Some(&web.origin())).await;
    assert_eq!(response.status(), 101);
    assert_eq!(response.headers()["upgrade"], "websocket");
    assert_eq!(response.headers()["connection"], "Upgrade");
    assert_eq!(response.headers()["sec-websocket-accept"], ACCEPT);
    let mut req = seen.try_recv().unwrap();
    assert_eq!(req.headers()["upgrade"], "websocket");
    assert_eq!(req.headers()["connection"], "Upgrade");
    assert_eq!(req.headers()["origin"], format!("http://{api}"));
    assert_eq!(req.headers()["cookie"], "session=ws-test");
    assert_eq!(req.headers()["sec-websocket-key"], KEY);
    assert_eq!(req.headers()["sec-websocket-version"], "13");
    assert!(seen.is_empty());
    let mut client = TokioIo::new(
        timeout(LIMIT, upgrade::on(&mut response))
            .await
            .unwrap()
            .unwrap(),
    );
    let mut server = TokioIo::new(
        timeout(LIMIT, upgrade::on(&mut req))
            .await
            .unwrap()
            .unwrap(),
    );
    timeout(LIMIT, async {
        let mask = [1, 2, 3, 4];
        let mut frame = [0x81, 0x85, 1, 2, 3, 4, 0, 0, 0, 0, 0];
        for (i, byte) in b"hello".iter().enumerate() {
            frame[6 + i] = byte ^ mask[i % 4];
        }
        client.write_all(&frame).await.unwrap();
        let mut received = [0; 11];
        server.read_exact(&mut received).await.unwrap();
        assert_eq!(received[..2], [0x81, 0x85]);
        let mut echo = [0x81, 5, 0, 0, 0, 0, 0];
        for i in 0..5 {
            echo[2 + i] = received[6 + i] ^ received[2 + i % 4];
        }
        assert_eq!(&echo[2..], b"hello");
        server.write_all(&echo).await.unwrap();
        let mut reply = [0; 7];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"\x81\x05hello");
    })
    .await
    .expect("WebSocket roundtrip timed out");
    web.stop().await;
    assert_eq!(
        timeout(LIMIT, client.read(&mut [0]))
            .await
            .unwrap()
            .unwrap(),
        0
    );
}
