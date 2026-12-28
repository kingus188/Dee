use super::reply::{error, response};
use super::routes::{chat_id, event, limit};
use crate::conversations;
use crate::state::App;
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{Method, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::sync::Arc;

fn export(name: &str, text: String) -> Response {
    (
        [
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}.md\""),
            ),
            (header::CONTENT_TYPE, "text/markdown; charset=utf-8".into()),
            (header::CACHE_CONTROL, "no-store".into()),
        ],
        text,
    )
        .into_response()
}
pub(super) async fn http(State(app): State<Arc<App>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path();
    if !path.starts_with("/api/") {
        return dee_web::serve_static(&app.root, &parts.uri, &parts.method).await;
    }
    let data = match parts.method {
        Method::GET => {
            if let Some(key) = path.strip_prefix("/api/teams/media/") {
                return match crate::channels::teams::triage::screenshot(&app, key) {
                    Ok((name, mime, bytes)) => {
                        let escaped: String =
                            url::form_urlencoded::byte_serialize(name.as_bytes()).collect();
                        (
                            [
                                (header::CONTENT_TYPE, mime),
                                (
                                    header::CONTENT_DISPOSITION,
                                    format!("inline; filename*=UTF-8''{escaped}"),
                                ),
                                (header::CACHE_CONTROL, "private, no-store".into()),
                                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
                                (header::CONTENT_SECURITY_POLICY, "default-src 'none'".into()),
                            ],
                            bytes,
                        )
                            .into_response()
                    }
                    Err(e) => response(e),
                };
            }
            if path.starts_with("/api/peers/tasks/")
                && path.contains("/artifacts/")
                && url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
                    .any(|(k, v)| k == "download" && v == "1")
            {
                let result = app.request("GET", &parts.uri.to_string(), &json!({})).await;
                if result.0 != 200 {
                    return response(result);
                }
                let item = &result.1["item"];
                if let (Some(name), Some(encoded)) = (item["name"].as_str(), item["data"].as_str())
                    && let Ok(data) = STANDARD.decode(encoded)
                {
                    let escaped: String = url::form_urlencoded::byte_serialize(name.as_bytes())
                        .collect::<String>()
                        .replace('+', "%20");
                    return (
                        [
                            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                            (
                                header::CONTENT_DISPOSITION,
                                format!("attachment; filename*=UTF-8''{escaped}"),
                            ),
                            (header::CACHE_CONTROL, "private, no-store".into()),
                            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
                            (header::CONTENT_SECURITY_POLICY, "default-src 'none'".into()),
                        ],
                        data,
                    )
                        .into_response();
                }
                return response(error(500, "结果文件格式无效"));
            }
            if let ["", "api", "conversations", id, "images", entry, index] =
                path.split('/').collect::<Vec<_>>().as_slice()
            {
                if let (Ok(cid), Ok(eid), Ok(i)) = (id.parse(), entry.parse(), index.parse())
                    && let Some(part) = conversations::image(&app.locked(), cid, eid, i)
                    && let (Some(mime), Some(encoded)) =
                        (part["mimeType"].as_str(), part["data"].as_str())
                    && let Ok(bytes) = STANDARD.decode(encoded)
                {
                    return (
                        [
                            (header::CONTENT_TYPE, mime),
                            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                            (header::CACHE_CONTROL, "private,no-store"),
                        ],
                        bytes,
                    )
                        .into_response();
                }
                return response(error(404, "图片不存在"));
            }
            if let Some(id) = chat_id(path, "/events") {
                return super::sse::subscribe(app, id);
            }
            if let Some(id) = chat_id(path, "/export.md") {
                let Ok(v) = event(&app, id) else {
                    return response(error(404, "会话不存在"));
                };
                let mut text = format!("# Dee 会话 {id}\n");
                for e in v["entries"].as_array().into_iter().flatten() {
                    if e["kind"] != "tool"
                        && let Some(s) = e["text"].as_str().filter(|s| !s.is_empty())
                    {
                        text.push_str(&format!(
                            "\n## {}\n\n{s}\n",
                            if e["kind"] == "user" {
                                "用户"
                            } else {
                                "助手"
                            }
                        ));
                    }
                }
                return export(&format!("conversation-{id}"), text);
            }
            if path == "/api/notes/export.md" {
                let (status, v) = app.request("GET", "/api/notes", &json!({})).await;
                if status != 200 {
                    return response((status, v));
                }
                return export(
                    "notes",
                    v["memos"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n\n---\n\n"),
                );
            }
            json!({})
        }
        Method::POST => {
            let Ok(raw) = to_bytes(body, limit(path)).await else {
                return response(error(413, "请求太大"));
            };
            if raw.is_empty() {
                json!({})
            } else {
                match serde_json::from_slice(&raw) {
                    Ok(value) => value,
                    Err(_) => return response(error(400, "请求不是合法 JSON")),
                }
            }
        }
        _ => return response(error(405, "请求方法无效")),
    };
    response(
        app.request(parts.method.as_str(), &parts.uri.to_string(), &data)
            .await,
    )
}
