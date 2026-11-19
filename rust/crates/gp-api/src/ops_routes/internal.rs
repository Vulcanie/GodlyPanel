//! The loopback routes the Node app calls when it still needs the ops work (ADR-014 item 2): a backup taken for the Discord
//! command, and forgetting a deleted server. They sit on the internal listener behind the proxy key, as the other internal
//! routes do, and answer 404 without it.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::Response;
use axum::routing::post;
use axum::Router;
use gp_backup::create::CreateRequest;
use gp_backup::types::Kind;
use serde_json::{json, Value};

use super::backups::{backup_error, created_json};
use super::host::OpsHost;
use crate::internal::require_key_for;
use crate::routes::{json_body, json_response};

async fn require_key(State(host): State<Arc<OpsHost>>, req: Request, next: Next) -> Response {
    require_key_for(&host.content.state, req, next).await
}

/// The internal ops routes, guarded by the proxy key.
pub fn router(host: Arc<OpsHost>) -> Router {
    Router::new()
        .route("/internal/ops/backups/{name}", post(create))
        .route("/internal/ops/forget/{name}", post(forget))
        .layer(from_fn_with_state(host.clone(), require_key))
        .with_state(host)
}

/// `POST /internal/ops/backups/{name}` with `{kind, reason, mode}`: takes the backup and waits for it. Answers the record, or
/// `{skipped, reason}`. A kind that is missing is `manual`, as Node's `ops.createBackup` sends it.
async fn create(
    State(host): State<Arc<OpsHost>>,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let fields = json_body(&body);
    let text = |key: &str| fields.get(key).and_then(Value::as_str).map(str::to_string);
    let kind = text("kind").map_or(Kind::Manual, |k| Kind::parse(&k));
    let request = CreateRequest {
        reason: text("reason"),
        mode: text("mode"),
        ..CreateRequest::new(kind)
    };
    match host.create_backup(&name, request).await {
        Ok(created) => json_response(200, &created_json(created)),
        Err(err) => backup_error(err),
    }
}

/// `POST /internal/ops/forget/{name}`: drops a deleted server from the scheduler and the metrics history.
async fn forget(State(host): State<Arc<OpsHost>>, Path(name): Path<String>) -> Response {
    host.forget_server(&name);
    json_response(200, &json!({ "ok": true }))
}
