use super::reply::{error, response};
use crate::{auth::Auth, config::env_value, state::App};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use chrono::Utc;
use std::sync::Arc;

const COOKIE: &str = "__Host-pi-durable-session=";
impl Auth {
    fn allowed(&self, headers: &HeaderMap) -> bool {
        if !self.basic_enabled() {
            return true;
        }
        if let Some(h) = headers.get(header::AUTHORIZATION) {
            return self.accepts_basic(h.as_bytes());
        }
        let mut cookies = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .flat_map(|s| s.split(';'))
            .filter_map(|s| s.trim().strip_prefix(COOKIE));
        let Some((time, token)) = cookies.next().and_then(|s| s.split_once('.')) else {
            return false;
        };
        let Ok(expires) = time.parse::<i64>() else {
            return false;
        };
        cookies.next().is_none() && self.valid_session(expires, token)
    }
}

fn same_origin(headers: &HeaderMap, local_only: bool) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if headers.get_all(header::HOST).iter().count() != 1
        || headers.get_all(header::ORIGIN).iter().count() > 1
        || host.contains(['/', '@', '\\', '?', '#'])
        || (local_only
            && !host
                .parse::<axum::http::uri::Authority>()
                .is_ok_and(|authority| {
                    matches!(authority.host(), "localhost" | "127.0.0.1" | "[::1]")
                }))
        || headers
            .get_all("sec-fetch-site")
            .iter()
            .any(|v| v.as_bytes().eq_ignore_ascii_case(b"cross-site"))
    {
        return false;
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && origin == url.origin().ascii_serialization()
        && url::Url::parse(&format!("{}://{host}", url.scheme()))
            .is_ok_and(|u| u.origin() == url.origin() && u.path() == "/")
}
pub(super) async fn authorize(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let allowed = if path == "/api/peers/socket" {
        // Desktop authenticates in the first frame, before any RPC is dispatched.
        app.auth.peers_enabled()
    } else if path.starts_with("/api/peers/") {
        (app.auth.basic_enabled() && app.auth.allowed(req.headers()))
            || req
                .headers()
                .get(header::AUTHORIZATION)
                .is_some_and(|h| app.auth.credential(h.as_bytes()))
    } else {
        !req.headers()
            .get(header::AUTHORIZATION)
            .is_some_and(|v| v.as_bytes().starts_with(b"Bearer "))
            && app.auth.allowed(req.headers())
    };
    if !allowed {
        return (
            StatusCode::UNAUTHORIZED,
            [(
                header::WWW_AUTHENTICATE,
                "Basic realm=\"Dee\", charset=\"UTF-8\"",
            )],
            "需要口令",
        )
            .into_response();
    }
    if !same_origin(
        req.headers(),
        !app.auth.basic_enabled() && env_value("AUTH_DISABLED") != "1",
    ) {
        return response(error(403, "只接受同源请求"));
    }
    let issue = app.auth.basic_enabled()
        && req.method() == Method::GET
        && req.uri().path() == "/api/info"
        && req.headers().contains_key(header::AUTHORIZATION);
    let mut res = next.run(req).await;
    if issue {
        let expires = Utc::now().timestamp() + 3600;
        let cookie = format!(
            "{COOKIE}{expires}.{}; Path=/; Max-Age=3600; HttpOnly; Secure; SameSite=Strict",
            app.auth.sign(expires)
        );
        res.headers_mut()
            .insert(header::SET_COOKIE, cookie.parse().expect("session cookie"));
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loopback_rejects_rebound_hosts_and_duplicate_origins() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "other.example".parse().unwrap());
        headers.insert(header::ORIGIN, "https://other.example".parse().unwrap());
        assert!(!same_origin(&headers, true));
        assert!(same_origin(&headers, false));
        headers.insert(header::HOST, "127.0.0.1:5000".parse().unwrap());
        headers.insert(header::ORIGIN, "http://127.0.0.1:5000".parse().unwrap());
        assert!(same_origin(&headers, true));
        headers.append(header::ORIGIN, "https://other.example".parse().unwrap());
        assert!(!same_origin(&headers, true));
    }

    #[test]
    fn cookie_requires_live_signature_and_single_value() {
        let auth = Auth::new("test");
        let mut headers = HeaderMap::new();
        assert!(!auth.allowed(&headers));
        let expires = Utc::now().timestamp() + 60;
        let token = format!("{COOKIE}{expires}.{}", auth.sign(expires));
        headers.insert(header::COOKIE, token.parse().unwrap());
        assert!(auth.allowed(&headers));
        assert!(!Auth::new("test").allowed(&headers));
        headers.append(header::COOKIE, token.parse().unwrap());
        assert!(!auth.allowed(&headers));
    }
}
