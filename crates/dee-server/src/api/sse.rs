use super::{
    reply::{error, response},
    routes::event,
};
use crate::state::App;
use axum::response::{
    IntoResponse, Response,
    sse::{Event, KeepAlive, Sse},
};
use std::{convert::Infallible, sync::Arc};
use tokio_stream::{StreamExt, wrappers::WatchStream};

pub(super) fn subscribe(app: Arc<App>, id: i64) -> Response {
    if event(&app, id).is_err() {
        return response(error(404, "会话不存在"));
    }
    let updates = WatchStream::new(app.changed.subscribe())
        .map(move |_| {
            event(&app, id)
                .ok()
                .map(|v| Ok::<_, Infallible>(Event::default().event("view").data(v.to_string())))
        })
        .take_while(Option::is_some)
        .map(Option::unwrap);
    Sse::new(updates)
        .keep_alive(KeepAlive::default())
        .into_response()
}
