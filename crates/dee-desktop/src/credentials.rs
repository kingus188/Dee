//! The menu is the only entry point for a password. Exchange it for the
//! server's short-lived host-only session before handing anything to WebKit.
use crate::{DesktopEvent, policy};
use reqwest::header::{HeaderMap, SET_COOKIE};
use std::{
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tao::event_loop::EventLoopProxy;
use url::Url;
use wry::cookie::{Cookie, SameSite};

pub const SESSION: &str = "__Host-pi-durable-session";
const FAILED: &str = "登录失败。请检查 HTTPS 地址、服务器证书和口令。";
const INVALID: &str = "服务器未签发有效的安全会话，请检查服务器登录设置。";
static OPEN: AtomicBool = AtomicBool::new(false);

pub fn login(proxy: EventLoopProxy<DesktopEvent>, root: Url) {
    if root.scheme() != "https" || OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        match prompt(&root) {
            Ok(None) => {}
            Ok(Some(password)) => {
                let result = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| FAILED)
                    .and_then(|runtime| runtime.block_on(exchange(&root, password)));
                match result {
                    Ok(cookie) => {
                        let _ = proxy.send_event(DesktopEvent::Login(Box::new(cookie)));
                    }
                    Err(reason) => report(reason),
                }
            }
            Err(reason) => report(reason),
        }
        OPEN.store(false, Ordering::Release);
    });
}

fn prompt(root: &Url) -> Result<Option<String>, &'static str> {
    let output = Command::new("/usr/bin/osascript")
        .env_clear()
        .args(["-e", r#"
on run argv
    try
        set question to "登录 " & (item 1 of argv) & return & "请输入 demo 的口令。仅用于本次登录。"
        set answer to display dialog question default answer "" with hidden answer buttons {"取消", "登录"} default button "登录" cancel button "取消" with title "Dee · 登录服务器" giving up after 90
        if gave up of answer then return ""
        return "ok " & (text returned of answer)
    on error number -128
        return ""
    end try
end run"#, "--", root.as_str()])
        .output().map_err(|_| FAILED)?;
    if !output.status.success() {
        return Err(FAILED);
    }
    let reply = std::str::from_utf8(&output.stdout).map_err(|_| FAILED)?;
    let reply = reply.strip_suffix('\n').ok_or(FAILED)?;
    if reply.is_empty() {
        return Ok(None);
    }
    let password = reply.strip_prefix("ok ").ok_or(FAILED)?;
    Ok(Some(password.to_owned()))
}

pub fn report(reason: &'static str) {
    let result = Command::new("/usr/bin/osascript")
        .env_clear()
        .args([
            "-e",
            r#"on run argv
display alert "Dee · 登录服务器" message (item 1 of argv) giving up after 30
end run"#,
            "--",
            reason,
        ])
        .output();
    if !result.is_ok_and(|result| result.status.success()) {
        eprintln!("{reason}");
    }
}

async fn exchange(root: &Url, password: String) -> Result<Cookie<'static>, &'static str> {
    if root.scheme() != "https" {
        return Err(FAILED);
    }
    let client = policy::client(root)?
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| FAILED)?;
    let response = client
        .get(root.join("/api/info").map_err(|_| FAILED)?)
        .basic_auth("demo", Some(password))
        .send()
        .await
        .map_err(|_| FAILED)?;
    if !response.status().is_success() {
        return Err(FAILED);
    }
    from_headers(root, response.headers())
}

pub fn valid_session(cookie: &Cookie<'_>) -> bool {
    cookie.name() == SESSION
        && cookie.path() == Some("/")
        && cookie.http_only() == Some(true)
        && cookie.secure() == Some(true)
        && !cookie.value().is_empty()
        && cookie
            .value()
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn from_headers(root: &Url, headers: &HeaderMap) -> Result<Cookie<'static>, &'static str> {
    let mut session = None;
    for header in headers.get_all(SET_COOKIE) {
        let text = header.to_str().map_err(|_| INVALID)?;
        let mut cookie = Cookie::parse(text.to_owned()).map_err(|_| INVALID)?;
        if cookie.name() != SESSION {
            continue;
        }
        if session.is_some()
            || !valid_session(&cookie)
            || cookie.domain().is_some()
            || cookie.same_site() != Some(SameSite::Strict)
            || !cookie
                .max_age()
                .is_some_and(|age| (1..=3600).contains(&age.whole_seconds()))
        {
            return Err(INVALID);
        }
        cookie.set_domain(root.host_str().ok_or(INVALID)?.to_owned());
        session = Some(cookie);
    }
    session.ok_or(INVALID)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_servers_host_only_session_can_enter_webkit() {
        let root = Url::parse("https://example.test:4433").unwrap();
        let raw =
            format!("{SESSION}=123.abc; Path=/; Max-Age=3600; HttpOnly; Secure; SameSite=Strict");
        let mut headers = HeaderMap::new();
        assert_eq!(from_headers(&root, &headers), Err(INVALID));
        headers.append(SET_COOKIE, raw.parse().unwrap());
        let cookie = from_headers(&root, &headers).unwrap();
        assert_eq!(cookie.domain(), root.host_str());
        assert!(valid_session(&cookie));
        headers.append(SET_COOKIE, raw.parse().unwrap());
        assert_eq!(from_headers(&root, &headers), Err(INVALID));
        for bad in [
            raw.replace("Secure", ""),
            raw.replace("HttpOnly", ""),
            raw.replace("Strict", "None"),
            raw.replace("3600", "0"),
            raw.replace("3600", "3601"),
            raw.replace("Path=/", "Path=/mail"),
            raw.replace("123.abc", "a,b"),
            format!("{raw}; Domain=example.test"),
        ] {
            headers.insert(SET_COOKIE, bad.parse().unwrap());
            assert_eq!(from_headers(&root, &headers), Err(INVALID));
        }
    }

    #[tokio::test]
    async fn never_submit_a_password_to_an_insecure_or_non_root_url() {
        for url in [
            "http://localhost",
            "http://example.test",
            "https://example.test/path",
            "https://u@example.test/",
        ] {
            assert!(
                exchange(&Url::parse(url).unwrap(), "fixture".into())
                    .await
                    .is_err()
            );
        }
    }
}
