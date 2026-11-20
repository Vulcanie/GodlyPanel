//! `/api/users`: the accounts, as Node's `routes/users.js` answers them. Admin only, which is how Node mounts them
//! (`requireRole("admin")`). The community code routes are in `invite.rs`; the sign-in list is the daemon's own.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{delete, get, put};
use axum::Router;
use gp_auth::password;
use gp_auth::users::{UserError, UserStore};
use serde_json::{json, Map, Value};

use super::{create_account, end_streams_of, name_of, password_text, public_of, Accounts};
use crate::audit::one_line;
use crate::routes::{
    error_response, finish_admin, js_string, json_body, json_response, require_admin, truthy,
    Caller,
};

pub(super) fn routes() -> Router<Arc<Accounts>> {
    Router::new()
        .route("/api/users", get(list).post(create))
        .route("/api/users/{id}", delete(remove))
        .route("/api/users/{id}/role", put(set_role))
        .route("/api/users/{id}/servers", put(set_servers))
        .route("/api/users/{id}/server-roles", put(set_server_roles))
        .route("/api/users/{id}/disabled", put(set_disabled))
        .route("/api/users/{id}/password", put(set_password))
}

async fn list(State(acc): State<Arc<Accounts>>, caller: Caller) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    json_response(200, &Value::Array(acc.state.users_read().public_views()))
}

async fn create(State(acc): State<Arc<Accounts>>, caller: Caller, body: Bytes) -> Response {
    let body = json_body(&body);
    let res = create_inner(&acc, &caller, &body).await;
    let what = format!(
        "created the account {} ({})",
        one_line(&js_string(body.get("username")), 60),
        one_line(&js_string(body.get("role")), 12)
    );
    finish_admin(&acc.state, &caller, "POST", "/users", &what, res)
}

async fn create_inner(acc: &Accounts, caller: &Caller, body: &Map<String, Value>) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    let username = js_string(body.get("username"));
    let password = password_text(body);
    let role = if truthy(body.get("role")) {
        js_string(body.get("role"))
    } else {
        "guest".to_string()
    };
    let servers = body.get("servers").cloned().unwrap_or(Value::Null);
    match create_account(&acc.state, &username, &password, &role, servers).await {
        Ok(user) => json_response(200, &public_of(&acc.state.users_read(), &user.id)),
        Err(message) => error_response(400, &message, None),
    }
}

async fn set_role(
    State(acc): State<Arc<Accounts>>,
    caller: Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let body = json_body(&body);
    let res = set_role_inner(&acc, &caller, &id, &body);
    let what = format!(
        "made {} {}",
        name_of(&acc.state, &id),
        one_line(&js_string(body.get("role")), 12)
    );
    finish_admin(&acc.state, &caller, "PUT", "/users/:id/role", &what, res)
}

fn set_role_inner(
    acc: &Accounts,
    caller: &Caller,
    id: &str,
    body: &Map<String, Value>,
) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    let book = acc.state.roles();
    let role = match body.get("role").and_then(Value::as_str) {
        Some(role) if book.is_known(role) => role.to_string(),
        _ => {
            let shown = js_text(body.get("role"));
            return error_response(400, &format!("Unknown role \"{shown}\"."), None);
        }
    };
    change_account(acc, id, |users| {
        users.set_role(id, &role, |r| book.is_known(r)).map(|_| ())
    })
}

async fn set_servers(
    State(acc): State<Arc<Accounts>>,
    caller: Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let body = json_body(&body);
    let res = match require_admin(&caller) {
        Err(refused) => refused,
        Ok(_) => {
            let servers = body.get("servers").cloned().unwrap_or(Value::Null);
            change_account(&acc, &id, |users| {
                users.set_servers(&id, &servers).map(|_| ())
            })
        }
    };
    let what = format!(
        "changed which servers {} can reach",
        name_of(&acc.state, &id)
    );
    finish_admin(&acc.state, &caller, "PUT", "/users/:id/servers", &what, res)
}

async fn set_server_roles(
    State(acc): State<Arc<Accounts>>,
    caller: Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let body = json_body(&body);
    let res = match require_admin(&caller) {
        Err(refused) => refused,
        Ok(_) => {
            let map = body.get("serverRoles").cloned().unwrap_or(Value::Null);
            let book = acc.state.roles();
            change_account(&acc, &id, |users| {
                users
                    .set_server_roles(&id, &map, |r| book.is_known(r))
                    .map(|_| ())
            })
        }
    };
    let what = "PUT /users/:id/server-roles".to_string();
    finish_admin(
        &acc.state,
        &caller,
        "PUT",
        "/users/:id/server-roles",
        &what,
        res,
    )
}

async fn set_disabled(
    State(acc): State<Arc<Accounts>>,
    caller: Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let body = json_body(&body);
    let disabled = truthy(body.get("disabled"));
    let res = match require_admin(&caller) {
        Err(refused) => refused,
        Ok(_) => change_account(&acc, &id, |users| {
            users.set_disabled(&id, disabled).map(|_| ())
        }),
    };
    let verb = if disabled { "disabled" } else { "enabled" };
    let what = format!("{verb} the account {}", name_of(&acc.state, &id));
    finish_admin(
        &acc.state,
        &caller,
        "PUT",
        "/users/:id/disabled",
        &what,
        res,
    )
}

async fn set_password(
    State(acc): State<Arc<Accounts>>,
    caller: Caller,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let body = json_body(&body);
    let res = set_password_inner(&acc, &caller, &id, &body).await;
    let what = format!("set a new password for {}", name_of(&acc.state, &id));
    finish_admin(
        &acc.state,
        &caller,
        "PUT",
        "/users/:id/password",
        &what,
        res,
    )
}

async fn set_password_inner(
    acc: &Accounts,
    caller: &Caller,
    id: &str,
    body: &Map<String, Value>,
) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    let username = match acc.state.users_read().get_by_id(id) {
        Some(user) => user.username,
        None => return error_response(400, "No such user.", None),
    };
    let plain = password_text(body);
    if let Some(problem) = password::problem(&plain, &username) {
        return error_response(400, &problem, None);
    }
    let hash = match tokio::task::spawn_blocking(move || password::hash(&plain)).await {
        Ok(Ok(hash)) => hash,
        Ok(Err(err)) => return error_response(400, &err, None),
        Err(err) => return error_response(400, &err.to_string(), None),
    };
    change_account(acc, id, |users| {
        users.set_password_hash(id, &hash).map(|_| ())
    })
}

async fn remove(
    State(acc): State<Arc<Accounts>>,
    caller: Caller,
    Path(id): Path<String>,
) -> Response {
    let res = remove_inner(&acc, &caller, &id);
    let what = format!("deleted the account {}", name_of(&acc.state, &id));
    finish_admin(&acc.state, &caller, "DELETE", "/users/:id", &what, res)
}

fn remove_inner(acc: &Accounts, caller: &Caller, id: &str) -> Response {
    if let Err(refused) = require_admin(caller) {
        return refused;
    }
    if acc.state.users_read().get_by_id(id).is_none() {
        return error_response(404, "No such user.", None);
    }
    let removed = acc.state.users_write().delete(id);
    match removed {
        Ok(()) => {
            end_streams_of(&acc.state, id);
            json_response(200, &json!({ "success": true }))
        }
        Err(err) => error_response(400, &err.to_string(), None),
    }
}

/// Runs one change to an account under the write lock. On success the account's live streams end and the reply is the account;
/// otherwise a 400 with the message.
fn change_account(
    acc: &Accounts,
    id: &str,
    change: impl FnOnce(&mut UserStore) -> Result<(), UserError>,
) -> Response {
    let outcome = {
        let mut users = acc.state.users_write();
        change(&mut users).map(|()| public_of(&users, id))
    };
    match outcome {
        Ok(user) => {
            end_streams_of(&acc.state, id);
            json_response(200, &user)
        }
        Err(err) => error_response(400, &err.to_string(), None),
    }
}

/// A value as a JavaScript template literal shows it, `undefined` and `null` included.
fn js_text(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(other) => js_string(Some(other)),
    }
}
