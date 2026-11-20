//! `/api/setup/*`: the first-run wizard (Node's `routes/setup.js`). The three pages are for the computer running the panel only and
//! close once an admin exists. The first admin is signed in here, where the Node app used to sign in behind the daemon (ADR-017).

use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use serde_json::{json, Map, Value};

use super::folder::check_folder;
use super::{create_account, password_text, Accounts};
use crate::identity::{issue_session, now_ms};
use crate::routes::{
    error_response, js_string, json_body, json_response, loopback_guard, with_cookie, Caller,
};

const DONE: &str = "Setup has already been completed.";

pub(super) fn routes() -> Router<Arc<Accounts>> {
    Router::new()
        .route("/api/setup/folder-defaults", get(folder_defaults))
        .route("/api/setup/check-folder", post(check))
        .route("/api/setup/admin", post(first_admin))
}

async fn folder_defaults(State(acc): State<Arc<Accounts>>, caller: Caller) -> Response {
    if let Some(refused) = loopback_guard(&caller.ip) {
        return refused;
    }
    if !acc.state.users_read().needs_setup() {
        return error_response(409, DONE, None);
    }
    json_response(200, &check_folder("", &acc.state.dirs.data_dir))
}

async fn check(State(acc): State<Arc<Accounts>>, caller: Caller, body: Bytes) -> Response {
    if let Some(refused) = loopback_guard(&caller.ip) {
        return refused;
    }
    if !acc.state.users_read().needs_setup() {
        return error_response(409, DONE, None);
    }
    let body = json_body(&body);
    json_response(
        200,
        &check_folder(&js_string(body.get("path")), &acc.state.dirs.data_dir),
    )
}

async fn first_admin(State(acc): State<Arc<Accounts>>, caller: Caller, body: Bytes) -> Response {
    if let Some(refused) = loopback_guard(&caller.ip) {
        return refused;
    }
    if !acc.state.users_read().needs_setup() {
        return error_response(409, DONE, None);
    }
    let body = json_body(&body);
    create_first_admin(&acc, &caller, &body).await
}

async fn create_first_admin(
    acc: &Accounts,
    caller: &Caller,
    body: &Map<String, Value>,
) -> Response {
    // Checked before the account is made, so a bad folder doesn't leave an account with a setup that has to be redone.
    let chosen = js_string(body.get("serversRoot")).trim().to_string();
    if !chosen.is_empty() {
        let report = check_folder(&chosen, &acc.state.dirs.data_dir);
        if report.get("ok").and_then(Value::as_bool) != Some(true) {
            let first = report
                .get("errors")
                .and_then(Value::as_array)
                .and_then(|errors| errors.first())
                .and_then(Value::as_str)
                .unwrap_or("");
            return error_response(400, first, None);
        }
    }
    let username = js_string(body.get("username"));
    let password = password_text(body);
    let user = match create_account(&acc.state, &username, &password, "admin", Value::Null).await {
        Ok(user) => user,
        Err(message) => return error_response(400, &message, None),
    };
    if !chosen.is_empty() {
        if let Err(message) = save_servers_root(&acc.state.dirs.config_path(), &chosen) {
            return error_response(400, &message, None);
        }
    }
    match issue_session(&acc.state, &user, &caller.facts(), "panel", now_ms()) {
        Ok((cookie, _)) => with_cookie(
            json_response(
                200,
                &json!({
                    "success": true,
                    "user": { "username": user.username, "role": user.role },
                }),
            ),
            &cookie,
        ),
        Err(err) => error_response(400, &err.to_string(), None),
    }
}

/// Node's `patchConfig({ paths: { serversRoot } })`, for that one key. The rest of `config.json` is kept as it is. A file that
/// can't be read is not overwritten.
fn save_servers_root(path: &Path, chosen: &str) -> Result<(), String> {
    let mut doc = match gp_store::atomic::read_json(path).map_err(|err| err.to_string())? {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    let mut paths = doc
        .get("paths")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    paths.insert("serversRoot".into(), Value::from(chosen));
    doc.insert("paths".into(), Value::Object(paths));
    gp_store::atomic::write_json_atomic(path, &Value::Object(doc)).map_err(|err| err.to_string())
}
