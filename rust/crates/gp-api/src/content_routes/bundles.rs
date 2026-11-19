//! The bundle routes the daemon answers itself (ADR-013, S5 wave 9). Administrators only, as the whole of Node's `/api` router is.
//!
//! Done here: `POST /api/uploads/bundle`, which streams the one `bundleFile` part to the staging folder Node reads, so an
//! upload id made here is planned and imported by either side (see `bundles/upload.rs`).
//!
//! Not done here yet: the export jobs (`POST /api/server/:serverName/export`, `GET /api/export-jobs/...`), the import plan
//! and import (`POST /api/import/plan`, `POST /api/import`, `GET /api/import-jobs/:id`). They have no route in this file, so
//! they reach the Node app through the proxy in front of this router, unchanged. The gaps are listed in the wave 9 report.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::response::Response;
use axum::routing::post;
use axum::Router;

use crate::content::ContentHost;
use crate::routes::{json_response, require_admin, Caller};

pub mod upload;

/// The bundles routes (public listener), merged in when the daemon owns content.
pub fn routes(host: Arc<ContentHost>) -> Router {
    Router::new()
        .route("/api/uploads/bundle", post(upload_bundle))
        .with_state(host)
}

/// `POST /api/uploads/bundle`: the form's `bundleFile`, streamed to disk. Answers `{uploadId}`.
async fn upload_bundle(
    State(host): State<Arc<ContentHost>>,
    caller: Caller,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(refusal) = require_admin(&caller) {
        upload::discard_rest(body);
        return refusal;
    }
    let Some(boundary) = upload::boundary_of(&parts.headers) else {
        upload::discard_rest(body);
        let (status, body) = upload::UploadError::Missing.response();
        return json_response(status, &body);
    };
    match upload::receive(&host.dirs.data_dir, &boundary, body, upload::UPLOAD_LIMIT).await {
        Ok(id) => json_response(200, &serde_json::json!({ "uploadId": id })),
        Err(err) => {
            if let upload::UploadError::Io(text) = &err {
                tracing::error!("saving a bundle upload failed: {text}");
            }
            let (status, body) = err.response();
            json_response(status, &body)
        }
    }
}
