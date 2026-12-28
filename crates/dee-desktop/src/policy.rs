use std::ffi::OsString;
use url::Url;

const DEFAULT_SERVER: &str = "http://127.0.0.1:3000";
const INVALID_SERVER: &str =
    "请指定 HTTPS 服务器根地址，本机可使用 HTTP。地址不能包含账号、路径、查询或片段。";

pub fn server_url() -> Result<Url, &'static str> {
    configured_server(|name| std::env::var_os(name))
}

pub(crate) fn configured_server(
    read: impl Fn(&str) -> Option<OsString>,
) -> Result<Url, &'static str> {
    let value = ["ASSISTANT_SERVER_URL", "ASSISTANT_WEB_URL"]
        .into_iter()
        .filter_map(read)
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_SERVER.into());
    let input = value.to_str().ok_or(INVALID_SERVER)?.trim();
    // Check the raw authority before URL parsing normalizes paths such as /%2e/.
    let (scheme, rest) = input.split_once("://").ok_or(INVALID_SERVER)?;
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || authority.is_empty()
        || authority.contains(['/', '\\', '@', '?', '#', '%'])
        || authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(INVALID_SERVER);
    }
    let url = Url::parse(input).map_err(|_| INVALID_SERVER)?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.port() != Some(0) && (url.scheme() == "https" || (url.scheme() == "http" && loopback)) {
        Ok(url)
    } else {
        Err(INVALID_SERVER)
    }
}

#[cfg(target_os = "macos")]
pub fn client(root: &Url) -> Result<reqwest::ClientBuilder, &'static str> {
    configured_server(|_| Some(root.as_str().into()))?;
    // Keep rustls chain, validity and hostname verification for every transport.
    Ok(reqwest::Client::builder()
        .https_only(root.scheme() == "https")
        .redirect(reqwest::redirect::Policy::none()))
}

pub fn allows_navigation(server: &Url, target: &str) -> bool {
    Url::parse(target).is_ok_and(|url| {
        // A blob URL can inherit an HTTPS origin without being a server page.
        url.scheme() == server.scheme()
            && url.origin() == server.origin()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(value: &str) -> Result<Url, &'static str> {
        configured_server(|_| Some(value.into()))
    }

    #[test]
    fn environment_precedence_and_fail_closed() {
        let resolve = |primary: &str| {
            configured_server(|key| match key {
                "ASSISTANT_SERVER_URL" => Some(primary.into()),
                "ASSISTANT_WEB_URL" => Some("https://legacy.test".into()),
                _ => None,
            })
        };
        assert_eq!(
            configured_server(|_| None).unwrap().as_str(),
            "http://127.0.0.1:3000/"
        );
        assert_eq!(resolve("").unwrap().as_str(), "https://legacy.test/");
        assert_eq!(
            resolve(" HTTPS://Dee.test:443/ ").unwrap().as_str(),
            "https://dee.test/"
        );
        assert!(resolve("invalid").is_err());
    }

    #[test]
    fn require_bare_server_origin_and_loopback_for_http() {
        for input in [
            "http://localhost",
            "http://127.0.0.1:3000",
            "http://[::1]:3000/",
            "https://dee.test:8443",
        ] {
            assert!(server(input).is_ok(), "{input}");
        }
        for input in [
            "http://localhost.test",
            "http://192.168.1.2",
            "http://127.0.0.2",
            "https://dee.test:0",
            "http://localhost:0",
            "file:///tmp",
            "wss://dee.test",
            "https:///dee.test",
            "https://dee.test//",
            "https://dee.test/path",
            "https://dee.test/../",
            "https://dee.test/%2e/",
            "https://dee.test\\x",
            "https://user@dee.test",
            "https://@dee.test",
            "https://dee.test?",
            "https://dee.test#",
            "https://dee.\ntest",
            "https:/other://dee.test",
        ] {
            assert!(server(input).is_err(), "{input}");
        }
    }

    #[test]
    fn keep_workspace_routes_but_reject_other_origins_and_schemes() {
        let base = server("https://dee.test").unwrap();
        assert!(allows_navigation(&base, "https://Dee.test:443/?a=1#chat"));
        assert!(allows_navigation(&base, "https://dee.test/api/info"));
        for target in [
            "https://dee.test.example/",
            "https://dee.test:444/",
            "http://dee.test/",
            "https://user@dee.test/",
            "https://dee.test@evil.test/",
            "blob:https://dee.test/id",
            "data:text/html,test",
            "javascript:void(0)",
            "file:///tmp",
            "dee://local/",
            "about:blank",
            "//dee.test/",
            "invalid",
        ] {
            assert!(!allows_navigation(&base, target), "{target}");
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn native_client_rejects_a_self_signed_server_before_sending_http() {
        use std::process::Stdio;
        use std::time::Duration;
        use tokio::{
            io::{AsyncBufReadExt, BufReader},
            process::Command,
            time::timeout,
        };
        // A disposable loopback TLS server with the right IP SAN but no trusted issuer.
        let dir = tempfile::tempdir().unwrap();
        let generated = Command::new("/usr/bin/openssl")
            .env_clear()
            .current_dir(dir.path())
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-keyout",
                "key.pem",
                "-out",
                "cert.pem",
            ])
            .output()
            .await
            .unwrap();
        assert!(generated.status.success());
        let mut tls = Command::new("/usr/bin/python3")
            .env_clear()
            .current_dir(dir.path())
            .args([
                "-I",
                "-c",
                r#"
import socket, ssl
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain("cert.pem", "key.pem")
with socket.socket() as listener:
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    listener.settimeout(5)
    print(listener.getsockname()[1], flush=True)
    with listener.accept()[0] as conn:
        conn.settimeout(5)
        try:
            ctx.wrap_socket(conn, server_side=True)
        except ssl.SSLError as error:
            if "UNKNOWN_CA" in error.reason:
                raise SystemExit(0)
            raise
        raise SystemExit("unexpected TLS acceptance")
"#,
            ])
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut output = BufReader::new(tls.stdout.take().unwrap()).lines();
        let port = timeout(Duration::from_secs(5), output.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let url = server(&format!("https://127.0.0.1:{port}")).unwrap();
        let client = client(&url)
            .unwrap()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let error = client.get(url).send().await.unwrap_err();
        assert!(error.is_connect(), "{error}");
        assert!(tls.wait().await.unwrap().success());
    }
}
