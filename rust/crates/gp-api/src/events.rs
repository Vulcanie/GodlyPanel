//! `GET /api/events`: the live-update stream (port of the Node `/events` route). Registered only when the daemon owns the process
//! engine, since the events come from it.

use std::convert::Infallible;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::header;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use serde_json::json;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

use crate::host::ProcessHost;
use crate::hub::{frame, Viewer, MAX_CLIENTS};
use crate::routes::{require_viewer, Caller};

fn stream_response(body: Body) -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(body)
        .unwrap_or_default()
}

async fn events(State(host): State<Arc<ProcessHost>>, caller: Caller) -> Response {
    let identity = match require_viewer(&host.state, &caller) {
        Ok(i) => i,
        Err(res) => return res,
    };
    let viewer = Viewer::of(Some(&identity));
    match host
        .hub
        .connect(viewer, None, None, MAX_CLIENTS, usize::MAX)
    {
        Ok(rx) => {
            let frames = ReceiverStream::new(rx)
                .map(|f| Ok::<Bytes, Infallible>(Bytes::copy_from_slice(f.as_bytes())));
            stream_response(Body::from_stream(frames))
        }
        Err(_) => {
            let said = frame(&json!({ "type": "error", "message": "Too many live connections." }));
            stream_response(Body::from(said.to_string()))
        }
    }
}

/// The public routes the process host adds.
pub fn routes(host: Arc<ProcessHost>) -> Router {
    Router::new()
        .route("/api/events", get(events))
        .with_state(host)
}
