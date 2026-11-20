//! `GET /api/server/:serverName/log`: the output a server writes when it runs without a window (Node's `readServerLog`, which
//! the `serverWindowRoutes` mount answers). Only the server's own log file; the window and launch parts stay in the other half.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path as UrlPath, Query, State};
use axum::response::Response;
use gp_process::logs::{read_log, server_log_path};
use serde_json::json;

use super::access::{admin_and_server, name_of};
use crate::panel::PanelHost;
use crate::routes::{error_response, json_response, Caller};

/// Node's `Number(text)` when it is an integer: `None` otherwise (an empty value is 0, as in JavaScript).
pub fn offset_of(raw: &str) -> Option<i64> {
    let text = raw.trim();
    if text.is_empty() {
        return Some(0);
    }
    let number: f64 = text.parse().ok()?;
    // Inside the range where every integer is exact, so the cast loses nothing.
    if number.is_finite() && number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0 {
        Some(number as i64)
    } else {
        None
    }
}

/// `GET /api/server/:serverName/log?offset=`.
pub async fn show(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let path = server_log_path(&host.process.engine.logs_dir, &name_of(&server));
    // Node keeps a negative offset: it reads the tail and `reset` is false. A missing or non-integer one is "no offset".
    let (start, reset_override) = match query.get("offset").and_then(|raw| offset_of(raw)) {
        Some(at) if at >= 0 => (Some(at as u64), None),
        Some(_) => (None, Some(false)),
        None => (None, None),
    };
    match read_log(&path, start) {
        Ok(read) if !read.exists => json_response(
            200,
            &json!({ "exists": false, "size": 0, "next": 0, "text": "" }),
        ),
        Ok(read) => json_response(
            200,
            &json!({
                "exists": true,
                "size": read.size,
                "next": read.next,
                "reset": reset_override.unwrap_or(read.reset),
                "text": read.text,
            }),
        ),
        Err(err) => {
            tracing::warn!("Reading the log of {} failed: {err}", name_of(&server));
            error_response(500, "Couldn't read the server's log.", None)
        }
    }
}
