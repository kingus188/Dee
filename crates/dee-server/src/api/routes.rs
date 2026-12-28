use super::reply::{Reply, error, failure};
use crate::{
    conversations::{self, dispatch},
    state::App,
};
use serde_json::{Value, json};
pub(super) fn chat_id(path: &str, end: &str) -> Option<i64> {
    path.strip_prefix("/api/conversations/")?
        .strip_suffix(end)?
        .parse()
        .ok()
}
pub(super) fn limit(path: &str) -> usize {
    if path == "/api/peers/conversations" {
        24 * 1024 * 1024
    } else if path.starts_with("/api/peers/tasks/") && path.ends_with("/artifacts") {
        1_500_000
    } else if chat_id(path, "/messages").is_some() || path == "/api/daylight/tasks/save" {
        14_000_000
    } else if path == "/api/notes" || chat_id(path, "/notes").is_some() {
        2_000_000
    } else {
        100_000
    }
}
pub(super) fn event(app: &App, id: i64) -> Result<Value, rusqlite::Error> {
    conversations::view(&app.locked(), id)
}
impl App {
    pub(super) async fn request(&self, method: &str, url: &str, b: &Value) -> Reply {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        if !matches!(method, "GET" | "POST")
            || !path.starts_with("/api/")
            || !b.is_object()
            || url.len() > 64000
        {
            return error(400, "请求格式无效");
        }
        let result = if path.starts_with("/api/peers/") {
            let result = crate::peers::dispatch(
                &self.locked(),
                method,
                url,
                b,
                self.models.model().is_some(),
            );
            if method == "POST" && result.0 < 400 {
                self.peer_changed.send_modify(|n| *n = n.wrapping_add(1));
            }
            result
        } else if let Some(result) = crate::tasks::execution::dispatch(self, method, path, b).await
        {
            result
        } else if path.starts_with("/api/daylight")
            || path.starts_with("/api/daily-reports")
            || path == "/api/notes"
        {
            match &self.business {
                Some(biz) => biz
                    .dispatch(method, url, b)
                    .await
                    .unwrap_or_else(|| error(404, "接口不存在")),
                None => error(503, "未连接 PostgreSQL 业务数据库"),
            }
        } else if let Some(result) = crate::channels::dispatch(self, method, url, b).await {
            result
        } else {
            let mut files = json!({});
            if method == "POST" && path.ends_with("/messages") && !b["attachments"].is_null() {
                let body = b.clone();
                match tokio::task::spawn_blocking(move || {
                    crate::conversations::attachments::parse(&body)
                })
                .await
                {
                    Ok(Ok((summaries, parts))) => {
                        if !summaries.is_empty() {
                            files = json!({"attachments":summaries,"parts":parts})
                        }
                    }
                    Ok(Err(e)) => return error(400, &e),
                    Err(_) => return error(500, "附件处理失败"),
                }
            }
            dispatch(self, &self.locked(), method, path, query, b, files).unwrap_or_else(failure)
        };
        if method == "POST" && result.0 < 400 {
            if path.ends_with("/archive") || path.ends_with("/remove") {
                self.peer_changed.send_modify(|n| *n = n.wrapping_add(1));
            }
            self.notify()
        }
        result
    }
}
