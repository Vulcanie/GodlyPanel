//! `GET` and `POST /api/batch-files/by-server/:serverName`: a server's launch script, read and saved from the panel (Node's
//! `routes/batchFiles.js`). The router is administrator-only and finds the server by its trimmed name.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use super::super::cfg::managed::{allowed_roots, file_error_response, read_managed, write_managed};
use crate::panel::PanelHost;
use crate::routes::{error_response, json_body, json_response, require_admin, Caller};

/// Node's `requireRole("admin")`, then `router.param`: the server with a start script the panel can edit, else a 404.
#[allow(clippy::result_large_err)]
async fn script_server(host: &PanelHost, caller: &Caller, name: &str) -> Result<Value, Response> {
    require_admin(caller)?;
    match host.content.servers.get(name.trim()).await {
        Some(server)
            if server
                .get("startScriptPath")
                .and_then(Value::as_str)
                .is_some_and(|p| !p.is_empty()) =>
        {
            Ok(server)
        }
        _ => Err(error_response(
            404,
            "That server has no start script the panel can edit.",
            None,
        )),
    }
}

/// The script's path as the record gives it.
fn script_path(server: &Value) -> String {
    server
        .get("startScriptPath")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

async fn roots_of(host: &PanelHost) -> Vec<String> {
    allowed_roots(
        &host.content.servers.all().await,
        &host.ops.config.document(),
    )
}

/// `GET /api/batch-files/by-server/:serverName`: the script as plain text.
pub async fn read(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let server = match script_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let roots = roots_of(&host).await;
    match read_managed(&script_path(&server), &roots) {
        Ok(text) => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response(),
        Err(err) => file_error_response(err, "the launch script"),
    }
}

/// `POST /api/batch-files/by-server/:serverName`: saves `{content}` as the script.
pub async fn write(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    body: Bytes,
) -> Response {
    let server = match script_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let Some(Value::String(content)) = json_body(&body).get("content").cloned() else {
        return error_response(
            400,
            "The script could not be saved because its text wasn't sent in the expected form. Reload the page and try again.",
            None,
        );
    };
    let roots = roots_of(&host).await;
    match write_managed(
        &host,
        &script_path(&server),
        &content,
        "start script editor",
        &roots,
    )
    .await
    {
        Ok(()) => json_response(
            200,
            &json!({ "success": true, "message": "Launch script saved." }),
        ),
        Err(err) => file_error_response(err, "the launch script"),
    }
}
