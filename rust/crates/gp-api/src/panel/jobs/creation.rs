//! Panel area: `GET /api/servers/create/:jobId`, the job-polling route of server creation (Node's `routes/api.js`). The creation
//! manager lives in the content owner (`content_routes::creation`, shared through [`ContentHost::creation`]); this route answers
//! the daemon's own jobs (ids starting with `rs_`) and every other id with Node's "Unknown job." (Node's job store is gone).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use serde_json::Value;

use crate::panel::PanelHost;
use crate::routes::{error_response, json_response, require_admin, Caller};

/// The route, merged in front of the 404.
pub fn routes(host: Arc<PanelHost>) -> Router {
    Router::new()
        .route("/api/servers/create/{jobId}", get(job))
        .with_state(host)
}

/// `GET /api/servers/create/:jobId`: the job's snapshot, with its id. Administrators only for the daemon's jobs.
async fn job(
    State(host): State<Arc<PanelHost>>,
    Path(job_id): Path<String>,
    caller: Caller,
) -> Response {
    let Some(inner) = job_id.strip_prefix(crate::content_routes::creation::job_prefix()) else {
        return error_response(404, "Unknown job.", None);
    };
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let Some(manager) = host.content.creation.get() else {
        return error_response(404, "Unknown job.", None);
    };
    let Some(snapshot) = manager.job(inner) else {
        return error_response(404, "Unknown job.", None);
    };
    let Ok(Value::Object(mut body)) = serde_json::to_value(&snapshot) else {
        return error_response(500, "The job could not be shown.", None);
    };
    body.insert("jobId".into(), Value::from(job_id));
    body.retain(|_, v| !v.is_null());
    json_response(200, &Value::Object(body))
}
