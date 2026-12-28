use axum::{
    Json,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

pub type Reply = (u16, Value);
pub fn error(status: u16, message: &str) -> Reply {
    (status, json!({"error":message}))
}
pub fn failure(_: rusqlite::Error) -> Reply {
    error(500, "本地存储操作失败")
}

pub(super) fn response((status, data): Reply) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(header::CACHE_CONTROL, "no-store")],
        Json(data),
    )
        .into_response()
}
