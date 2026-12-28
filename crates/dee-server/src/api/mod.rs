mod auth;
mod http;
pub(crate) mod reply;
mod routes;
mod socket;
mod sse;

use crate::state::App;
use axum::{Router, extract::State, http::HeaderMap, middleware, routing::get};
use std::sync::Arc;

pub(crate) fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/api/socket", get(socket::upgrade))
        .route("/api/peers/socket", get(socket::peer_upgrade))
        .fallback(http::http)
        .layer(middleware::from_fn_with_state(app.clone(), auth::authorize))
        .route(
            "/channels/wechat/incoming",
            axum::routing::post(
                |State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes| {
                    crate::channels::wechat::incoming(app, headers, body)
                },
            )
            .layer(axum::extract::DefaultBodyLimit::max(100_000)),
        )
        .with_state(app)
}
