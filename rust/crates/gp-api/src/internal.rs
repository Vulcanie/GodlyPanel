//! The loopback API the Node app uses to drive the process engine (ADR-012). It is served on its own listener, never on the public
//! one, and every request must carry the key the daemon and Node share (`x-gp-proxy-key`).
//!
//! Answers are JSON. A failure is `{error}` with the HTTP status the Node code gave the same failure (409 refused, 503 could not
//! check, 500 otherwise).

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::StatusCode;
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use gp_process::control::{effective_window_mode, ProcError};
use gp_process::entry::ServerEntry;
use gp_process::intent::Desired;
use gp_process::lifecycle;
use gp_process::poll;
use gp_process::state;
use serde_json::{json, Value};

use crate::host::ProcessHost;
use crate::hub::Audience;
use crate::routes::{error_response, json_body, json_response};
use crate::state::AppState;

/// The longest a job may wait for another to finish before it gets its lock.
const MAX_WAIT_MS: u64 = 10 * 60 * 1000;

/// Whether two keys are the same, taking as long to say no as to say yes.
fn same_key(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0));
    }
    diff == 0
}

/// Whether the request carries the proxy key this daemon shares with the Node app. Shared by every internal route group.
pub(crate) fn key_matches(state: &AppState, req: &Request) -> bool {
    let key = state.secrets.proxy_key.as_bytes();
    let given = req
        .headers()
        .get("x-gp-proxy-key")
        .map(|v| v.as_bytes())
        .unwrap_or_default();
    !key.is_empty() && same_key(key, given)
}

/// Answers a request without the key as "not found", so the internal surface cannot be told apart from no surface.
pub(crate) async fn require_key_for(state: &AppState, req: Request, next: Next) -> Response {
    if !key_matches(state, &req) {
        return StatusCode::NOT_FOUND.into_response();
    }
    next.run(req).await
}

async fn require_key(State(host): State<Arc<ProcessHost>>, req: Request, next: Next) -> Response {
    require_key_for(&host.state, req, next).await
}

fn proc_error(e: &ProcError) -> Response {
    error_response(e.status, &e.message, None)
}

fn not_found() -> Response {
    error_response(404, "Server not found.", None)
}

#[allow(clippy::result_large_err)]
fn entry_of(host: &ProcessHost, name: &str) -> Result<ServerEntry, Response> {
    host.engine.servers.get(name).ok_or_else(not_found)
}

fn text(body: &serde_json::Map<String, Value>, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn query_value(query: Option<&str>, key: &str) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| v.to_string())
    })
}

async fn health(State(host): State<Arc<ProcessHost>>) -> Response {
    json_response(
        200,
        &json!({
            "ok": true,
            "owner": "rust",
            "servers": host.engine.servers.all().len(),
            "streams": host.hub.count(),
            "leases": host.leases.len(),
        }),
    )
}

async fn snapshot(State(host): State<Arc<ProcessHost>>) -> Response {
    json_response(200, &host.snapshot())
}

async fn feed(State(host): State<Arc<ProcessHost>>, RawQuery(query): RawQuery) -> Response {
    let after = query_value(query.as_deref(), "after")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let (events, last) = host.feed.after(after);
    json_response(200, &json!({ "events": events, "last": last }))
}

async fn start(State(host): State<Arc<ProcessHost>>, Path(name): Path<String>) -> Response {
    let entry = match entry_of(&host, &name) {
        Ok(e) => e,
        Err(r) => return r,
    };
    match host.engine.start(&entry).await {
        Ok(o) => {
            let mode = effective_window_mode(&entry, &(host.engine.default_window_mode)());
            json_response(
                200,
                &json!({ "success": o.success, "message": o.message, "windowMode": mode }),
            )
        }
        Err(e) => proc_error(&e),
    }
}

async fn stop(State(host): State<Arc<ProcessHost>>, Path(name): Path<String>) -> Response {
    let entry = match entry_of(&host, &name) {
        Ok(e) => e,
        Err(r) => return r,
    };
    match host.engine.stop(&entry).await {
        Ok(o) => json_response(200, &json!({ "success": o.success, "message": o.message })),
        Err(e) => proc_error(&e),
    }
}

async fn poll(State(host): State<Arc<ProcessHost>>, Path(name): Path<String>) -> Response {
    match host.poller.poll_now(&name).await {
        Some(status) => json_response(200, &serde_json::to_value(status).unwrap_or(Value::Null)),
        None => not_found(),
    }
}

/// A server was removed from the panel: forget what the engine knows of it.
async fn forget(State(host): State<Arc<ProcessHost>>, Path(name): Path<String>) -> Response {
    host.engine.pids.forget(&name);
    host.engine.intent.forget(&name);
    host.supervisor.reset_recovery(&name);
    json_response(200, &json!({ "ok": true }))
}

async fn reset_recovery(
    State(host): State<Arc<ProcessHost>>,
    Path(name): Path<String>,
) -> Response {
    host.supervisor.reset_recovery(&name);
    json_response(200, &json!({ "ok": true }))
}

async fn rcon(
    State(host): State<Arc<ProcessHost>>,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let entry = match entry_of(&host, &name) {
        Ok(e) => e,
        Err(r) => return r,
    };
    let command = text(&json_body(&body), "command");
    match host.engine.send_rcon_command(&entry, &command).await {
        Ok(reply) => json_response(200, &json!({ "response": reply })),
        Err(e) => proc_error(&e),
    }
}

async fn broadcast(
    State(host): State<Arc<ProcessHost>>,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let entry = match entry_of(&host, &name) {
        Ok(e) => e,
        Err(r) => return r,
    };
    let message = text(&json_body(&body), "message");
    let sent = lifecycle::broadcast(&host.engine, &entry, &message).await;
    json_response(200, &json!({ "sent": sent.sent, "reason": sent.reason }))
}

/// What the Node code asks of a server before touching it: is it running, has it really stopped, is its program alive.
async fn server_state(
    State(host): State<Arc<ProcessHost>>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let entry = match entry_of(&host, &name) {
        Ok(e) => e,
        Err(r) => return r,
    };
    // The Node app's own reading (`seenOnline`) can be a few seconds old, and a server that has just stopped must not count as
    // running: the daemon's reading is used, and confirmed with a fresh probe. A busy game that does not answer the probe is
    // still running while its own program is there.
    let _node_reading = query_value(query.as_deref(), "seenOnline");
    let polled = host.poller.status(&name).is_some_and(|s| s.online);
    let seen_online = polled
        && poll::probe(&host.engine, &entry, state::shared_snapshot())
            .await
            .online;
    let running = state::is_server_running(&host.engine, &entry, seen_online).await
        || (polled && state::is_program_alive(&host.engine, &entry, false).await == Some(true));
    let fully_stopped = state::is_fully_stopped(&host.engine, &entry).await;
    let alive = state::is_program_alive(&host.engine, &entry, false).await;
    let intent = host.engine.intent.get(&name).map(|d| match d {
        Desired::Running => "running",
        Desired::Stopped => "stopped",
    });
    json_response(
        200,
        &json!({
            "running": running,
            "fullyStopped": fully_stopped,
            "programAlive": alive,
            "pid": host.engine.pids.live_pid(&name),
            "intent": intent,
        }),
    )
}

async fn ops_acquire(State(host): State<Arc<ProcessHost>>, body: Bytes) -> Response {
    let body = json_body(&body);
    let (name, op) = (text(&body, "name"), text(&body, "op"));
    if name.is_empty() || op.is_empty() {
        return error_response(400, "name and op are required.", None);
    }
    let wait = body
        .get("wait")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(MAX_WAIT_MS);
    let guard = if wait == 0 {
        host.engine.ops.try_acquire(&name, &op).ok()
    } else {
        tokio::time::timeout(
            Duration::from_millis(wait),
            host.engine.ops.acquire(&name, &op),
        )
        .await
        .ok()
    };
    match guard {
        Some(guard) => {
            let token = host.leases.add(&name, guard);
            json_response(200, &json!({ "token": token }))
        }
        None => {
            let holder = host.engine.ops.current(&name);
            let message = format!(
                "{name} is busy ({}). Try again when it has finished.",
                holder.as_deref().unwrap_or("another job")
            );
            json_response(
                409,
                &json!({ "error": message, "code": "server_busy", "op": holder }),
            )
        }
    }
}

async fn ops_renew(State(host): State<Arc<ProcessHost>>, body: Bytes) -> Response {
    let token = text(&json_body(&body), "token");
    if !host.leases.renew(&token) {
        return error_response(404, "That lock is no longer held.", Some("lease_gone"));
    }
    json_response(
        200,
        &json!({ "ok": true, "cancelled": host.leases.cancelled(&token).unwrap_or(false) }),
    )
}

async fn ops_release(State(host): State<Arc<ProcessHost>>, body: Bytes) -> Response {
    let token = text(&json_body(&body), "token");
    json_response(200, &json!({ "released": host.leases.release(&token) }))
}

async fn ops_label(State(host): State<Arc<ProcessHost>>, body: Bytes) -> Response {
    let body = json_body(&body);
    let (token, op) = (text(&body, "token"), text(&body, "op"));
    if op.is_empty() || !host.leases.relabel(&token, &op) {
        return error_response(404, "That lock is no longer held.", Some("lease_gone"));
    }
    json_response(200, &json!({ "ok": true }))
}

async fn ops_cancel(State(host): State<Arc<ProcessHost>>, body: Bytes) -> Response {
    let name = text(&json_body(&body), "name");
    json_response(200, &json!({ "cancelled": host.engine.ops.cancel(&name) }))
}

/// Node publishes an event to the live streams. `audience` says who hears it; without one, everyone signed in does.
async fn publish(State(host): State<Arc<ProcessHost>>, body: Bytes) -> Response {
    let body = json_body(&body);
    let Some(payload) = body.get("payload").filter(|p| p.is_object()) else {
        return error_response(400, "payload is required.", None);
    };
    match body.get("audience") {
        None | Some(Value::Null) => host.hub.broadcast_all(payload),
        Some(a) => match serde_json::from_value::<Audience>(a.clone()) {
            Ok(audience) => host.hub.broadcast(payload, &audience, &host.state.roles()),
            Err(_) => return error_response(400, "That audience is not understood.", None),
        },
    }
    json_response(200, &json!({ "ok": true }))
}

/// Cut the live streams of a user or of one sign-in (`dropSessionsFor`, `dropStreamsForSession`).
async fn drop_streams(State(host): State<Arc<ProcessHost>>, body: Bytes) -> Response {
    let body = json_body(&body);
    let user = body
        .get("userId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let sid = body.get("sid").and_then(Value::as_str).map(str::to_string);
    if user.is_none() && sid.is_none() {
        return error_response(400, "userId or sid is required.", None);
    }
    let dropped = host
        .hub
        .drop_where(|v| user.is_some() && v.user_id == user || sid.is_some() && v.sid == sid);
    json_response(200, &json!({ "dropped": dropped }))
}

/// The internal API.
pub fn router(host: Arc<ProcessHost>) -> Router {
    Router::new()
        .route("/internal/health", get(health))
        .route("/internal/snapshot", get(snapshot))
        .route("/internal/feed", get(feed))
        .route("/internal/process/{name}/start", post(start))
        .route("/internal/process/{name}/stop", post(stop))
        .route("/internal/process/{name}/poll", post(poll))
        .route("/internal/process/{name}/forget", post(forget))
        .route(
            "/internal/process/{name}/reset-recovery",
            post(reset_recovery),
        )
        .route("/internal/process/{name}/rcon", post(rcon))
        .route("/internal/process/{name}/broadcast", post(broadcast))
        .route("/internal/process/{name}/state", get(server_state))
        .route("/internal/ops/acquire", post(ops_acquire))
        .route("/internal/ops/renew", post(ops_renew))
        .route("/internal/ops/release", post(ops_release))
        .route("/internal/ops/label", post(ops_label))
        .route("/internal/ops/cancel", post(ops_cancel))
        .route("/internal/events", post(publish))
        .route("/internal/streams/drop", post(drop_streams))
        .layer(from_fn_with_state(host.clone(), require_key))
        .with_state(host)
}

/// Serve the internal API on `listener` until the task is stopped.
pub async fn serve(
    listener: tokio::net::TcpListener,
    host: Arc<ProcessHost>,
) -> std::io::Result<()> {
    axum::serve(listener, router(host)).await
}

/// Serve an already-built internal router (the process routes and the content routes, merged by the daemon).
pub async fn serve_router(listener: tokio::net::TcpListener, app: Router) -> std::io::Result<()> {
    axum::serve(listener, app).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_compared_whole() {
        assert!(same_key(b"abc", b"abc"));
        assert!(!same_key(b"abc", b"abd"));
        assert!(!same_key(b"abc", b"ab"));
        assert!(!same_key(b"ab", b"abc"));
        assert!(same_key(b"", b""));
    }

    #[test]
    fn query_values_are_picked_out() {
        assert_eq!(
            query_value(Some("after=5&x=1"), "after").as_deref(),
            Some("5")
        );
        assert_eq!(query_value(Some("x=1"), "after"), None);
        assert_eq!(query_value(None, "after"), None);
    }
}
