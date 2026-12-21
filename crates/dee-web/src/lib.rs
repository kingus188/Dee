mod gateway;
pub use gateway::gateway;

use axum::{
    body::Body,
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use percent_encoding::percent_decode_str;
use std::{io::ErrorKind, path::Path};
use tokio::fs;
use tokio_util::io::ReaderStream;

fn error(status: StatusCode) -> Response {
    let message = match status {
        StatusCode::BAD_REQUEST => "Bad request",
        StatusCode::FORBIDDEN => "Forbidden",
        StatusCode::METHOD_NOT_ALLOWED => "Method not allowed",
        StatusCode::BAD_GATEWAY => "API unavailable",
        _ => "Not found",
    };
    (
        status,
        [(header::X_CONTENT_TYPE_OPTIONS, "nosniff")],
        message,
    )
        .into_response()
}

fn mime(path: &Path) -> Option<&'static str> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "html" => "text/html; charset=utf-8",
            "css" => "text/css; charset=utf-8",
            "js" => "text/javascript; charset=utf-8",
            "json" => "application/json; charset=utf-8",
            "txt" => "text/plain; charset=utf-8",
            "svg" => "image/svg+xml",
            "jpg" | "jpeg" => "image/jpeg",
            "png" => "image/png",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "ico" => "image/x-icon",
            "woff" => "font/woff",
            "woff2" => "font/woff2",
            "ttf" => "font/ttf",
            "otf" => "font/otf",
            _ => return None,
        },
    )
}

// The API's dist also contains compiled application modules and tests.
fn public_asset(path: &str) -> bool {
    if matches!(
        path,
        "index.html"
            | "app.js"
            | "style.css"
            | "tasks.css"
            | "workspace.css"
            | "chat.css"
            | "teams-conversations.css"
            | "daily-reports.css"
            | "daylight.css"
            | "task-workspace.css"
            | "today.css"
            | "inbox.css"
            | "notifications.css"
            | "notes.css"
            | "editor.css"
            | "desktop-agent.css"
            | "lane-editor.css"
            | "prototype.css"
            | "code-card.css"
            | "code-reader.css"
            | "assets/lucide-LICENSE"
            | "assets/open-markdown-lane-LICENSE"
            | "vendor/katex/LICENSE"
    ) {
        return true;
    }
    let lower = path.to_ascii_lowercase();
    (path.starts_with("assets/") || path.starts_with("vendor/"))
        && !lower
            .split('/')
            .any(|s| matches!(s, "" | "test" | "tests" | "__tests__"))
        && !lower.contains(".test.")
        && !lower.contains(".spec.")
        && matches!(
            Path::new(path).extension().and_then(|s| s.to_str()),
            Some(
                "js" | "css"
                    | "svg"
                    | "png"
                    | "jpg"
                    | "jpeg"
                    | "gif"
                    | "webp"
                    | "ico"
                    | "woff"
                    | "woff2"
                    | "ttf"
                    | "otf"
            )
        )
}

fn immutable(path: &str) -> bool {
    path.strip_prefix("assets/app-")
        .or_else(|| path.strip_prefix("assets/chunk-"))
        .and_then(|s| s.strip_suffix(".js"))
        .is_some_and(|hash| {
            hash.len() == 8
                && hash
                    .bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        })
}

fn valid_target(uri: &Uri) -> bool {
    uri.scheme().is_none()
        && uri.authority().is_none()
        && uri.path().starts_with('/')
        && !uri.path().starts_with("//")
}

/// Use after authentication and API/channel routing. Missing routes never return the SPA.
pub async fn serve_static(root: &Path, uri: &Uri, method: &Method) -> Response {
    serve(root, uri, method, false).await
}

async fn serve(root: &Path, uri: &Uri, method: &Method, spa: bool) -> Response {
    let mut response = match file_response(root, uri, method, spa).await {
        Ok(response) => response,
        Err(status) if spa || status == StatusCode::METHOD_NOT_ALLOWED => error(status),
        Err(_) => error(StatusCode::NOT_FOUND),
    };
    if method == Method::HEAD {
        *response.body_mut() = Body::empty();
    }
    response
}

fn check_path(path: &str, spa: bool) -> Result<(), StatusCode> {
    if path.starts_with('/') || path.contains(['\\', '\0']) || path.split('/').any(|s| s == "..") {
        return Err(StatusCode::FORBIDDEN);
    }
    if path.split('/').any(|s| s.starts_with('.'))
        || path.chars().any(char::is_control)
        || (!spa && !public_asset(path))
        || (spa
            && Path::new(path).extension().is_some()
            && matches!(mime(Path::new(path)), None | Some("font/ttf" | "font/otf")))
    {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(())
}

async fn file_response(
    root: &Path,
    uri: &Uri,
    method: &Method,
    spa: bool,
) -> Result<Response, StatusCode> {
    use StatusCode as S;
    if !matches!(*method, Method::GET | Method::HEAD) {
        return Err(S::METHOD_NOT_ALLOWED);
    }
    let raw = uri.path();
    if !valid_target(uri)
        || raw.split('%').skip(1).any(|s| {
            !s.get(..2)
                .is_some_and(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
        })
    {
        return Err(S::BAD_REQUEST);
    }
    let decoded = percent_decode_str(&raw[1..])
        .decode_utf8()
        .map_err(|_| S::BAD_REQUEST)?;
    let requested = if decoded.is_empty() {
        "index.html"
    } else {
        &decoded
    };
    check_path(requested, spa)?;
    let root = fs::canonicalize(root).await.map_err(|_| S::NOT_FOUND)?;
    let candidate = root.join(requested);
    if !candidate.starts_with(&root) {
        return Err(S::FORBIDDEN);
    }
    let mut target = match fs::canonicalize(&candidate).await {
        Err(e) if spa && e.kind() == ErrorKind::NotFound && candidate.extension().is_none() => {
            fs::canonicalize(root.join("index.html")).await
        }
        other => other,
    }
    .map_err(|_| S::NOT_FOUND)?;
    if !target.starts_with(&root) {
        return Err(S::FORBIDDEN);
    }
    let mut info = fs::metadata(&target).await.map_err(|_| S::NOT_FOUND)?;
    if spa && info.is_dir() {
        target = fs::canonicalize(target.join("index.html"))
            .await
            .map_err(|_| S::NOT_FOUND)?;
        info = fs::metadata(&target).await.map_err(|_| S::NOT_FOUND)?;
    }
    let relative = target
        .strip_prefix(&root)
        .map_err(|_| S::FORBIDDEN)?
        .to_str()
        .ok_or(S::NOT_FOUND)?
        .replace(std::path::MAIN_SEPARATOR, "/");
    check_path(&relative, spa)?;
    if !info.is_file() {
        return Err(S::NOT_FOUND);
    }
    let content_type = match mime(&target) {
        Some(value) => value,
        None if !spa => "text/plain; charset=utf-8",
        None => return Err(S::NOT_FOUND),
    };
    let cache = if immutable(if spa { &relative } else { requested }) {
        "private, max-age=31536000, immutable"
    } else {
        "private, no-cache"
    };
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(ReaderStream::new(
            fs::File::open(target).await.map_err(|_| S::NOT_FOUND)?,
        ))
    };
    Ok(Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, info.len())
        .header(header::CACHE_CONTROL, cache)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::X_FRAME_OPTIONS, "SAMEORIGIN")
        .header(header::REFERRER_POLICY, "same-origin")
        .body(body)
        .expect("static headers"))
}
