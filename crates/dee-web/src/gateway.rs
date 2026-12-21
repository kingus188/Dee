use crate::{error, serve, valid_target};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header::*},
    response::Response,
};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioIo},
};
use std::{path::PathBuf, sync::Arc};
use url::Url;

struct Gateway {
    root: PathBuf,
    origin: Uri,
    host_header: HeaderValue,
    origin_header: HeaderValue,
    client: Client<HttpsConnector<HttpConnector>, Body>,
}

pub fn gateway(root: PathBuf, api_origin: &str) -> Result<Router, &'static str> {
    let invalid = "API_ORIGIN must be an HTTP(S) origin without credentials or a path";
    let parsed = Url::parse(api_origin).map_err(|_| invalid)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || api_origin.contains(['@', '\\'])
    {
        return Err(invalid);
    }
    let serialized = parsed.origin().ascii_serialization();
    let origin: Uri = serialized.parse().map_err(|_| invalid)?;
    let authority = origin.authority().ok_or(invalid)?;
    let host_header = HeaderValue::from_str(authority.as_str()).map_err(|_| invalid)?;
    let origin_header = HeaderValue::from_str(&serialized).map_err(|_| invalid)?;
    let https = HttpsConnectorBuilder::new()
        .with_webpki_roots()
        .https_or_http()
        .enable_http1()
        .build();
    let client = Client::builder(TokioExecutor::new())
        .pool_max_idle_per_host(0)
        .build(https);
    Ok(Router::new()
        .fallback(dispatch)
        .with_state(Arc::new(Gateway {
            root,
            origin,
            host_header,
            origin_header,
            client,
        })))
}

fn valid_client(req: &Request, websocket: bool) -> bool {
    let headers = req.headers();
    let Some(host) = headers.get(HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if headers.get_all(HOST).iter().count() != 1
        || host.contains(['/', '@', '\\', '?', '#'])
        || host.chars().any(char::is_whitespace)
        || headers
            .get_all("sec-fetch-site")
            .iter()
            .any(|v| v.as_bytes().eq_ignore_ascii_case(b"cross-site"))
    {
        return false;
    }
    let mut origins = headers.get_all(ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return !websocket
            && matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS)
            && Url::parse(&format!("http://{host}")).is_ok();
    };
    if origins.next().is_some() {
        return false;
    }
    let scheme = if origin.as_bytes().starts_with(b"https://") {
        "https"
    } else {
        "http"
    };
    Url::parse(&format!("{scheme}://{host}"))
        .is_ok_and(|url| origin == url.origin().ascii_serialization().as_str())
}

fn clean_headers(headers: &mut HeaderMap) {
    let nominated: Vec<_> = headers
        .get_all(CONNECTION)
        .iter()
        .flat_map(|value| value.as_bytes().split(|&c| c == b','))
        .filter_map(|name| HeaderName::from_bytes(name.trim_ascii()).ok())
        .collect();
    for name in nominated {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-connection",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}

fn is_websocket(headers: &HeaderMap) -> bool {
    headers.get_all(UPGRADE).iter().count() == 1
        && headers[UPGRADE]
            .as_bytes()
            .eq_ignore_ascii_case(b"websocket")
        && headers.get_all(CONNECTION).iter().any(|value| {
            value
                .as_bytes()
                .split(|&c| c == b',')
                .any(|s| s.trim_ascii().eq_ignore_ascii_case(b"upgrade"))
        })
}

fn upgrade(headers: &mut HeaderMap) {
    headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
    headers.insert(UPGRADE, HeaderValue::from_static("websocket"));
}

async fn dispatch(State(state): State<Arc<Gateway>>, mut req: Request) -> Response {
    use StatusCode as S;
    if !valid_target(req.uri()) {
        return error(S::BAD_REQUEST);
    }
    let websocket = req.headers().contains_key(UPGRADE);
    if !valid_client(&req, websocket) {
        return error(S::FORBIDDEN);
    }
    let path = req.uri().path();
    let api = path == "/api" || path.starts_with("/api/");
    if websocket && (!api || req.method() != Method::GET || !is_websocket(req.headers())) {
        return error(S::BAD_REQUEST);
    }
    if !api {
        return serve(&state.root, req.uri(), req.method(), true).await;
    }

    let downstream = websocket.then(|| hyper::upgrade::on(&mut req));
    let headers = req.headers_mut();
    let has_origin = headers.contains_key(ORIGIN);
    clean_headers(headers);
    headers.retain(|k, _| {
        !matches!(k.as_str(), "forwarded" | "x-real-ip") && !k.as_str().starts_with("x-forwarded-")
    });
    headers.insert(HOST, state.host_header.clone());
    if has_origin {
        headers.insert(ORIGIN, state.origin_header.clone());
    }
    if websocket {
        upgrade(headers);
    }
    // Only the path and query come from the client, including during upgrades.
    let mut parts = state.origin.clone().into_parts();
    parts.path_and_query = req.uri().path_and_query().cloned();
    *req.uri_mut() = Uri::from_parts(parts).expect("HTTP origin and validated request target");
    let Ok(mut response) = state.client.request(req).await else {
        return error(S::BAD_GATEWAY);
    };
    if response.status() == S::SWITCHING_PROTOCOLS {
        let Some(downstream) = downstream else {
            return error(S::BAD_GATEWAY);
        };
        if !is_websocket(response.headers()) {
            return error(S::BAD_GATEWAY);
        }
        let upstream = hyper::upgrade::on(&mut response);
        clean_headers(response.headers_mut());
        upgrade(response.headers_mut());
        tokio::spawn(async move {
            if let Ok((client, server)) = tokio::try_join!(downstream, upstream) {
                // Once switched, an I/O failure can only close the tunnel.
                let _ = tokio::io::copy_bidirectional(
                    &mut TokioIo::new(client),
                    &mut TokioIo::new(server),
                )
                .await;
            }
        });
    } else {
        clean_headers(response.headers_mut());
        if websocket {
            response
                .headers_mut()
                .insert(CONNECTION, HeaderValue::from_static("close"));
        }
    }
    response.map(Body::new)
}
