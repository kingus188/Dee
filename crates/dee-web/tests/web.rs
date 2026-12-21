use axum::{body::to_bytes, http::Method};
use dee_web::{gateway, serve_static};
use std::{fs, net::SocketAddr, path::Path, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

fn dist() -> tempfile::TempDir {
    let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let root = temp.path().join("dist");
    fs::create_dir_all(root.join("assets")).unwrap();
    fs::write(root.join("index.html"), "web").unwrap();
    fs::write(root.join("assets/app-A2345678.js"), "entry").unwrap();
    fs::write(root.join("assets/example.test.js"), "test").unwrap();
    fs::write(root.join("private.css"), "private").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        fs::write(temp.path().join("outside.js"), "outside").unwrap();
        symlink("../../outside.js", root.join("assets/out.js")).unwrap();
        symlink("../private.css", root.join("assets/local.css")).unwrap();
    }
    temp
}

#[tokio::test]
async fn embedded_static_only_serves_public_build_files() {
    let temp = dist();
    let root = temp.path().join("dist");
    for path in [
        "/api",
        "/channels/incoming",
        "/conversation/1",
        "/private.css",
        "/assets/example.test.js",
        "/assets/out.js",
        "/assets/local.css",
        "/%2e%2e/outside.js",
        "/%zz",
        "/assets/.hidden",
        "//index.html",
    ] {
        let response = serve_static(&root, &path.parse().unwrap(), &Method::GET).await;
        assert_eq!(response.status(), 404, "{path}");
    }
    let page = serve_static(&root, &"/".parse().unwrap(), &Method::GET).await;
    assert_eq!(page.headers()["cache-control"], "private, no-cache");
    assert_eq!(page.headers()["x-frame-options"], "SAMEORIGIN");
    assert_eq!(to_bytes(page.into_body(), 100).await.unwrap(), "web");
    let head = serve_static(
        &root,
        &"/assets/app-A2345678.js?v=2".parse().unwrap(),
        &Method::HEAD,
    )
    .await;
    assert_eq!(
        head.headers()["cache-control"],
        "private, max-age=31536000, immutable"
    );
    assert_eq!(head.headers()["content-length"], "5");
    assert!(to_bytes(head.into_body(), 100).await.unwrap().is_empty());
}

async fn listen(root: &Path, upstream: SocketAddr) -> SocketAddr {
    let app = gateway(root.to_owned(), &format!("http://{upstream}")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

async fn read_until(stream: &mut TcpStream, suffix: &[u8]) -> String {
    timeout(Duration::from_secs(3), async {
        let mut data = Vec::new();
        while !data.ends_with(suffix) {
            data.push(stream.read_u8().await.unwrap());
            assert!(data.len() < 4096);
        }
        String::from_utf8(data).unwrap()
    })
    .await
    .expect("timed out waiting for data")
}

#[tokio::test]
async fn standalone_rejects_unsafe_requests_before_proxying_and_preserves_spa_routes() {
    let temp = dist();
    let root = temp.path().join("dist");
    for bad in [
        "file:///tmp",
        "http://user@localhost",
        "http://localhost/path",
        "https://localhost?x",
    ] {
        assert!(gateway(root.clone(), bad).is_err());
    }
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listen(&root, unused.local_addr().unwrap()).await;
    drop(unused);
    for (request, expected) in [
        ("GET /conversation/1 HTTP/1.1", 200),
        (
            "GET /assets/out.js HTTP/1.1",
            if cfg!(unix) { 403 } else { 404 },
        ),
        ("GET /%2e%2e/outside.js HTTP/1.1", 403),
        ("GET /%00.txt HTTP/1.1", 403),
        ("GET /%zz HTTP/1.1", 400),
        ("GET /main.js.map HTTP/1.1", 404),
        ("GET //other/api HTTP/1.1", 400),
        ("GET http://other/api HTTP/1.1", 400),
        ("POST /api HTTP/1.1", 403),
        ("POST /api HTTP/1.1\r\nOrigin: http://evil.test", 403),
        (
            "POST /api HTTP/1.1\r\nOrigin: https://app.test\r\nOrigin: https://app.test",
            403,
        ),
        ("GET /api HTTP/1.1\r\nSec-Fetch-Site: cross-site", 403),
        (
            "GET /api/socket HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: websocket",
            403,
        ),
        ("GET /api?x=1 HTTP/1.1", 502),
    ] {
        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(format!("{request}\r\nHost: app.test\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let response = read_until(&mut client, b"\r\n\r\n").await;
        assert!(
            response.starts_with(&format!("HTTP/1.1 {expected} ")),
            "{request}: {response}"
        );
    }
}

#[tokio::test]
async fn proxy_streams_in_both_directions_and_filters_headers() {
    let api = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = api.local_addr().unwrap();
    let mut client = TcpStream::connect(listen(Path::new("."), upstream).await)
        .await
        .unwrap();
    client.write_all(b"POST /api/upload?x=1 HTTP/1.1\r\nHost: app.test:443\r\nOrigin: https://app.test\r\nCookie: a=b\r\nConnection: keep-alive, x-drop\r\nX-Drop: bad\r\nX-Forwarded-Host: bad\r\nContent-Length: 9\r\n\r\nfirst").await.unwrap();
    let (mut server, _) = timeout(Duration::from_secs(3), api.accept())
        .await
        .unwrap()
        .unwrap();
    let request = read_until(&mut server, b"\r\n\r\nfirst").await;
    assert!(request.starts_with("POST /api/upload?x=1 HTTP/1.1"));
    assert!(request.contains(&format!("origin: http://{upstream}\r\n")));
    assert!(request.contains(&format!("host: {upstream}\r\n")));
    assert!(request.contains("cookie: a=b"));
    assert!(!request.contains("bad"));
    server.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: X-Drop\r\nX-Drop: bad\r\nSet-Cookie: a=b\r\nSet-Cookie: c=d\r\n\r\nfirst").await.unwrap();
    let response = read_until(&mut client, b"first").await;
    assert_eq!(response.matches("set-cookie:").count(), 2);
    assert!(!response.contains("bad"));
    client.write_all(b"last").await.unwrap();
    assert_eq!(read_until(&mut server, b"last").await, "last");
    server.write_all(b"last").await.unwrap();
    assert_eq!(read_until(&mut client, b"last").await, "last");
}

#[tokio::test]
async fn websocket_preserves_handshake_and_bytes_buffered_during_upgrade() {
    let api = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = api.local_addr().unwrap();
    let mut client = TcpStream::connect(listen(Path::new("."), upstream).await)
        .await
        .unwrap();
    client.write_all(b"GET /api/socket HTTP/1.1\r\nHost: app.test\r\nOrigin: http://app.test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n\x81\x81\x01\x02\x03\x04i").await.unwrap();
    let (mut server, _) = timeout(Duration::from_secs(3), api.accept())
        .await
        .unwrap()
        .unwrap();
    let request = read_until(&mut server, b"\r\n\r\n").await;
    assert!(request.contains(&format!("origin: http://{upstream}\r\n")));
    assert!(request.contains("sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ=="));
    server.write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n\x81\x01h").await.unwrap();
    let response = read_until(&mut client, b"\r\n\r\n").await;
    assert!(response.starts_with("HTTP/1.1 101 "));
    assert!(response.contains("sec-websocket-accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
    timeout(Duration::from_secs(3), async {
        let mut frame = [0; 7];
        server.read_exact(&mut frame).await.unwrap();
        assert_eq!(&frame, b"\x81\x81\x01\x02\x03\x04i");
        client.read_exact(&mut frame[..3]).await.unwrap();
        assert_eq!(&frame[..3], b"\x81\x01h");
    })
    .await
    .unwrap();
}
