//! `GET` and `PUT /api/server/:serverName/options`: whether a server restarts when it crashes, starts with the panel, and
//! restarts when it stops answering (Node's `routes/operations.js`, over `data/serverOptions.js`). The file is
//! `state/server-options.json`; the write keeps every other key, as Node's `setOptions` does. The recovery part is the
//! supervisor's view of the server.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use gp_process::options::OptionsStore;
use serde_json::{json, Map, Value};

use super::{lookup, ServersHost};
use crate::identity::Identity;
use crate::panel::players::role_for;
use crate::routes::{error_response, json_body, json_response, Caller};

const CONTROL: &str = "server.control";
const OPTIONS: &str = "server.options";

/// Node's `requirePermission` for one server: the role that applies there grants the permission, and the account may
/// reach the server.
#[allow(clippy::result_large_err)]
pub(super) fn require(
    host: &ServersHost,
    identity: &Identity,
    server: &str,
    permission: &str,
) -> Result<(), Response> {
    if !host
        .panel
        .state
        .roles()
        .can(role_for(identity, server), permission)
    {
        return Err(error_response(
            403,
            "You don't have access to that.",
            Some("forbidden"),
        ));
    }
    let reachable = identity.role == "admin"
        || identity
            .servers
            .as_ref()
            .is_none_or(|list| list.iter().any(|s| s == server));
    if !reachable {
        return Err(error_response(
            403,
            "You don't have access to that server.",
            Some("forbidden_server"),
        ));
    }
    Ok(())
}

/// The options file of this daemon.
fn store(host: &ServersHost) -> OptionsStore {
    OptionsStore::new(
        host.panel
            .state
            .dirs
            .data_dir
            .join("state")
            .join("server-options.json"),
    )
}

/// The answer both routes give: the four settings and the recovery state.
fn answer(host: &ServersHost, name: &str) -> Value {
    let options = store(host).get(name);
    let recovery = host.panel.process.supervisor.recovery_state(name);
    json!({
        "autoRestart": options.auto_restart,
        "autoStart": options.auto_start,
        "restartWhenUnresponsive": options.restart_when_unresponsive,
        "unresponsiveMinutes": options.unresponsive_minutes,
        "recovery": recovery,
    })
}

/// `GET /api/server/:serverName/options`.
pub async fn show(
    State(host): State<Arc<ServersHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let identity = match caller.identity.clone() {
        Some(identity) => identity,
        None => return error_response(401, "Sign in required.", Some("unauthenticated")),
    };
    if let Err(refused) = lookup(&host, &name).await {
        return refused;
    }
    if let Err(refused) = require(&host, &identity, &name, CONTROL) {
        return refused;
    }
    json_response(200, &answer(&host, &name))
}

/// Node's `setOptions` input check: a flag is true or false, the minutes a whole number from 1 to 240.
#[allow(clippy::result_large_err)]
fn patch_of(body: &Map<String, Value>) -> Result<Map<String, Value>, Response> {
    let mut patch = Map::new();
    for key in ["autoRestart", "autoStart"] {
        let Some(value) = body.get(key) else { continue };
        let Value::Bool(flag) = value else {
            return Err(error_response(
                400,
                &format!("{key} must be true or false."),
                None,
            ));
        };
        patch.insert(key.to_string(), Value::Bool(*flag));
    }
    if let Some(value) = body.get("restartWhenUnresponsive") {
        let Value::Bool(flag) = value else {
            return Err(error_response(
                400,
                "restartWhenUnresponsive must be true or false.",
                None,
            ));
        };
        patch.insert("restartWhenUnresponsive".to_string(), Value::Bool(*flag));
    }
    if let Some(value) = body.get("unresponsiveMinutes") {
        match whole_number(value) {
            Some(m) if (1..=240).contains(&m) => {
                patch.insert("unresponsiveMinutes".to_string(), json!(m));
            }
            _ => {
                return Err(error_response(
                    400,
                    "unresponsiveMinutes must be a whole number from 1 to 240.",
                    None,
                ))
            }
        }
    }
    Ok(patch)
}

/// A JSON number with no fraction (JavaScript's `Number.isInteger`).
fn whole_number(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.fract() == 0.0 && f.abs() < 9.0e15)
                .map(|f| f as i64)
        }),
        _ => None,
    }
}

/// `PUT /api/server/:serverName/options`.
pub async fn set(
    State(host): State<Arc<ServersHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    body: Bytes,
) -> Response {
    let identity = match caller.identity.clone() {
        Some(identity) => identity,
        None => return error_response(401, "Sign in required.", Some("unauthenticated")),
    };
    if let Err(refused) = lookup(&host, &name).await {
        return refused;
    }
    if let Err(refused) = require(&host, &identity, &name, OPTIONS) {
        return refused;
    }
    let patch = match patch_of(&json_body(&body)) {
        Ok(patch) => patch,
        Err(refused) => return refused,
    };
    if let Err(refused) = write_patch(&host, &name, patch).await {
        return refused;
    }
    json_response(200, &answer(&host, &name))
}

/// Merges the patch into the server's entry and writes the file back, one write at a time. Every other key stays.
#[allow(clippy::result_large_err)]
async fn write_patch(
    host: &ServersHost,
    name: &str,
    patch: Map<String, Value>,
) -> Result<(), Response> {
    let _guard = host.options_lock.lock().await;
    let path = host
        .panel
        .state
        .dirs
        .data_dir
        .join("state")
        .join("server-options.json");
    let mut all = match gp_store::atomic::read_json(&path) {
        Ok(Some(Value::Object(map))) => map,
        _ => Map::new(),
    };
    let mut own = match all.get(name) {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    for (key, value) in patch {
        own.insert(key, value);
    }
    all.insert(name.to_string(), Value::Object(own));
    gp_store::atomic::write_json_atomic(&path, &Value::Object(all))
        .map_err(|err| error_response(500, &err.to_string(), None))
}
