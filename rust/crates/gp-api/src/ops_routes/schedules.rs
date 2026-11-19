//! The schedule routes under `/api/schedules` (ADR-014, note section 7), ported from `src/server/routes/operations.js`. A caller
//! needs the permission of the route (`schedules.view` or `schedules.manage`), and an operator somewhere. The list shows a task
//! when the caller can reach at least one of its servers. Creating a task checks the caller can reach every server it names
//! (ADR-014 fix: Node did not check). Changes are audited the way Node's audit trail words the fallback.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{get, post, put};
use axum::Router;
use gp_sched::runner::TaskView;
use serde_json::{json, Value};

use super::host::OpsHost;
use super::scheduler_runtime::Schedules;
use crate::access::RoleBook;
use crate::identity::Identity;
use crate::routes::{error_response, finish_admin, json_response, Caller};

const NO_SUCH: &str = "No such schedule.";

/// The schedule routes, merged in when the daemon owns ops.
pub fn routes(host: Arc<OpsHost>) -> Router {
    Router::new()
        .route("/api/schedules", get(list).post(create))
        .route("/api/schedules/{id}", put(update).delete(remove))
        .route("/api/schedules/{id}/run", post(run))
        .with_state(host)
}

fn forbidden() -> Response {
    error_response(403, "You don't have access to that.", Some("forbidden"))
}

/// Node's `requireOperator` and `requirePermission` without a server: signed in, the role grants something, and the role
/// grants the route's permission. A per-server role does not apply here.
#[allow(clippy::result_large_err)]
fn gate(host: &OpsHost, caller: &Caller, permission: &str) -> Result<Identity, Response> {
    let identity = caller
        .identity
        .clone()
        .ok_or_else(|| error_response(401, "Sign in required.", Some("unauthenticated")))?;
    let book = host.content.state.roles();
    if !operates_somewhere(&book, &identity) {
        return Err(forbidden());
    }
    if !book.can(&identity.role, permission) {
        return Err(forbidden());
    }
    Ok(identity)
}

/// True when the role grants something, or any per-server role does (never the `admin` entry).
fn operates_somewhere(book: &RoleBook, identity: &Identity) -> bool {
    if !book.permission_names(&identity.role).is_empty() {
        return true;
    }
    identity
        .server_roles
        .iter()
        .flatten()
        .any(|(_, role)| role != "admin" && !book.permission_names(role).is_empty())
}

/// Node's `canAccessServer`: admins, and anyone not limited to a list of servers, reach every server.
fn can_access(identity: &Identity, server: &str) -> bool {
    identity.role == "admin"
        || identity
            .servers
            .as_ref()
            .is_none_or(|list| list.iter().any(|s| s == server))
}

/// The scheduler, once the ops runtime has started it.
#[allow(clippy::result_large_err)]
fn scheduler(host: &OpsHost) -> Result<Arc<Schedules>, Response> {
    host.scheduler
        .get()
        .cloned()
        .ok_or_else(|| error_response(503, "The scheduler isn't running yet.", None))
}

/// A scheduler error as Node's route answers it: its status and message, with no code.
fn schedule_error(err: gp_sched::Error) -> Response {
    error_response(err.status(), &err.to_string(), None)
}

fn parse(body: &Bytes) -> Value {
    serde_json::from_slice::<Value>(body).unwrap_or(Value::Null)
}

async fn list(State(host): State<Arc<OpsHost>>, caller: Caller) -> Response {
    let identity = match gate(&host, &caller, "schedules.view") {
        Ok(identity) => identity,
        Err(refused) => return refused,
    };
    let sched = match scheduler(&host) {
        Ok(sched) => sched,
        Err(refused) => return refused,
    };
    let rows: Vec<Value> = sched
        .list()
        .iter()
        .filter(|view| view.task.servers.iter().any(|s| can_access(&identity, s)))
        .map(TaskView::to_value)
        .collect();
    json_response(200, &Value::Array(rows))
}

async fn create(State(host): State<Arc<OpsHost>>, caller: Caller, body: Bytes) -> Response {
    let res = create_inner(&host, &caller, &body);
    finish_admin(
        &host.content.state,
        &caller,
        "POST",
        "/schedules",
        "POST /schedules",
        res,
    )
}

fn create_inner(host: &OpsHost, caller: &Caller, body: &Bytes) -> Response {
    let identity = match gate(host, caller, "schedules.manage") {
        Ok(identity) => identity,
        Err(refused) => return refused,
    };
    let input = parse(body);
    // ADR-014 fix: a task may only name servers the caller can reach.
    if let Some(servers) = input.get("servers").and_then(Value::as_array) {
        let outside = servers
            .iter()
            .filter_map(Value::as_str)
            .any(|s| !can_access(&identity, s));
        if outside {
            return error_response(
                403,
                "You don't have access to that server.",
                Some("forbidden_server"),
            );
        }
    }
    let sched = match scheduler(host) {
        Ok(sched) => sched,
        Err(refused) => return refused,
    };
    match sched.add(&input) {
        Ok(view) => json_response(200, &view.to_value()),
        Err(err) => schedule_error(err),
    }
}

async fn update(
    State(host): State<Arc<OpsHost>>,
    Path(id): Path<String>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let res = update_inner(&host, &caller, &id, &body);
    finish_admin(
        &host.content.state,
        &caller,
        "PUT",
        "/schedules/:id",
        "PUT /schedules/:id",
        res,
    )
}

fn update_inner(host: &OpsHost, caller: &Caller, id: &str, body: &Bytes) -> Response {
    if let Err(refused) = gate(host, caller, "schedules.manage") {
        return refused;
    }
    let sched = match scheduler(host) {
        Ok(sched) => sched,
        Err(refused) => return refused,
    };
    match sched.update(id, &parse(body)) {
        Ok(Some(view)) => json_response(200, &view.to_value()),
        Ok(None) => error_response(404, NO_SUCH, None),
        Err(err) => schedule_error(err),
    }
}

async fn remove(
    State(host): State<Arc<OpsHost>>,
    Path(id): Path<String>,
    caller: Caller,
) -> Response {
    let res = remove_inner(&host, &caller, &id);
    finish_admin(
        &host.content.state,
        &caller,
        "DELETE",
        "/schedules/:id",
        "DELETE /schedules/:id",
        res,
    )
}

fn remove_inner(host: &OpsHost, caller: &Caller, id: &str) -> Response {
    if let Err(refused) = gate(host, caller, "schedules.manage") {
        return refused;
    }
    let sched = match scheduler(host) {
        Ok(sched) => sched,
        Err(refused) => return refused,
    };
    match sched.remove(id) {
        Ok(true) => json_response(200, &json!({ "success": true })),
        Ok(false) => error_response(404, NO_SUCH, None),
        Err(err) => schedule_error(err),
    }
}

/// Runs a task in the background; the result shows in the activity log and on the schedule.
async fn run(State(host): State<Arc<OpsHost>>, Path(id): Path<String>, caller: Caller) -> Response {
    let res = run_inner(&host, &caller, &id);
    finish_admin(
        &host.content.state,
        &caller,
        "POST",
        "/schedules/:id/run",
        "POST /schedules/:id/run",
        res,
    )
}

fn run_inner(host: &OpsHost, caller: &Caller, id: &str) -> Response {
    if let Err(refused) = gate(host, caller, "schedules.manage") {
        return refused;
    }
    let sched = match scheduler(host) {
        Ok(sched) => sched,
        Err(refused) => return refused,
    };
    if !sched.list().iter().any(|view| view.task.id == id) {
        return error_response(404, NO_SUCH, None);
    }
    let worker = sched.clone();
    let id = id.to_string();
    // A run can take minutes (countdowns, backups), so it goes to a blocking thread and the request is answered now. A run
    // already in progress is refused quietly, as Node does.
    tokio::task::spawn_blocking(move || {
        if let Err(err) = worker.run_task(&id, true) {
            tracing::warn!("a manual schedule run failed: {err}");
        }
    });
    json_response(202, &json!({ "started": true }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use std::collections::BTreeMap;

    fn identity(role: &str, servers: Option<Vec<&str>>) -> Identity {
        Identity {
            id: "u1".into(),
            username: "mod".into(),
            role: role.into(),
            servers: servers.map(|list| list.into_iter().map(String::from).collect()),
            server_roles: None::<BTreeMap<String, String>>,
            sid: String::new(),
        }
    }

    #[test]
    fn an_admin_reaches_every_server_and_a_limited_moderator_only_theirs() {
        assert!(can_access(&identity("admin", Some(vec!["A"])), "B"));
        assert!(can_access(&identity("moderator", None), "B"));
        let limited = identity("moderator", Some(vec!["A"]));
        assert!(can_access(&limited, "A"));
        assert!(!can_access(&limited, "B"));
    }

    #[test]
    fn a_body_that_is_not_json_is_null_and_so_fails_validation() {
        assert_eq!(parse(&Bytes::from_static(b"not json")), Value::Null);
    }
}
