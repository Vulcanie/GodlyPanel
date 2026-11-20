//! `/api/auth/*`: sign in, sign out, who am I, preferences, change password.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::header;
use axum::response::Response;
use gp_auth::limiter::LoginLimiter;
use gp_auth::password;
use gp_auth::token;
use serde_json::{json, Map, Value};

use super::{
    error_response, js_string, json_body, json_response, record, require_viewer, truthy,
    with_cookie, with_header, Caller,
};
use crate::audit::one_line;
use crate::identity::now_ms;
use crate::state::AppState;

/// The 429 the sign-in and change-password routes answer with when a limiter says wait.
fn rate_limited(limiter: &LoginLimiter, ip: &str, account: &str) -> Option<Response> {
    let wait = limiter.check(ip, account)?;
    let res = error_response(
        429,
        &format!(
            "Too many failed sign-in attempts. Try again in {} minute(s).",
            wait.div_ceil(60)
        ),
        Some("rate_limited"),
    );
    Some(with_header(res, header::RETRY_AFTER, &wait.to_string()))
}

/// Compares a password against a hash on a blocking thread (bcrypt takes a quarter of a second).
async fn check_password(password: String, hash: String) -> bool {
    tokio::task::spawn_blocking(move || password::verify(&password, &hash))
        .await
        .unwrap_or(false)
}

/// `POST /api/auth/login`
pub async fn login(State(state): State<Arc<AppState>>, caller: Caller, body: Bytes) -> Response {
    let body = json_body(&body);
    let account = js_string(body.get("username"));

    if let Some(res) = rate_limited(&state.limiter, &caller.ip, &account) {
        return res;
    }
    if !truthy(body.get("username")) || !truthy(body.get("password")) {
        return error_response(400, "Username and password are required.", None);
    }
    if state.users_read().needs_setup() {
        return error_response(409, "Setup has not been completed.", Some("setup_required"));
    }

    let supplied = body
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let user = state.users_read().get_by_username(&account);
    let usable = user.as_ref().filter(|u| !u.disabled);
    // A missing or disabled account costs the same time as a wrong password.
    let hash = usable.map_or_else(
        || password::dummy_hash().to_string(),
        |u| u.password_hash.clone(),
    );
    let matched = check_password(supplied, hash).await;

    let Some(user) = usable.filter(|_| matched) else {
        state.limiter.record_failure(&caller.ip, &account);
        let name = one_line(&account, 40);
        record(
            &state.audit,
            "auth.failed",
            "warn",
            &format!("A sign-in as \"{name}\" failed."),
            &[("user", &name), ("ip", &caller.ip)],
        );
        return error_response(401, "Incorrect username or password.", None);
    };

    state.limiter.clear(&account);
    let now = now_ms();
    let (cookie, _evicted) =
        match crate::identity::issue_session(&state, user, &caller.facts(), "panel", now) {
            Ok(done) => done,
            Err(err) => {
                tracing::error!("couldn't record a sign-in: {err}");
                return error_response(500, "Couldn't start a session.", None);
            }
        };
    if user.role != "guest" {
        record(
            &state.audit,
            "auth.signed_in",
            "info",
            &format!("{} ({}) signed in.", user.username, user.role),
            &[
                ("user", &user.username),
                ("role", &user.role),
                ("ip", &caller.ip),
            ],
        );
    }
    with_cookie(
        json_response(
            200,
            &json!({ "user": { "username": user.username, "role": user.role } }),
        ),
        &cookie,
    )
}

/// `POST /api/auth/logout`
pub async fn logout(State(state): State<Arc<AppState>>, caller: Caller) -> Response {
    if let Some(who) = &caller.identity {
        if who.role != "guest" {
            record(
                &state.audit,
                "auth.signed_out",
                "info",
                &format!("{} ({}) signed out.", who.username, who.role),
                &[("user", &who.username), ("ip", &caller.ip)],
            );
        }
        match state.sessions.revoke(&who.sid) {
            Ok(ids) => state.sessions_ended(&ids),
            Err(err) => tracing::warn!("couldn't end a sign-in: {err}"),
        }
    }
    with_cookie(
        json_response(200, &json!({ "success": true })),
        &token::clear_cookie(),
    )
}

/// `GET /api/auth/me`
pub async fn me(State(state): State<Arc<AppState>>, caller: Caller) -> Response {
    let Some(who) = &caller.identity else {
        let setup = state.users_read().needs_setup();
        return json_response(
            401,
            &json!({
                "error": "Not signed in.",
                "code": if setup { "setup_required" } else { "unauthenticated" },
                "setupRequired": setup,
            }),
        );
    };
    let book = state.roles();
    let (permissions, per_server) = book.describe(&who.role, who.server_roles.as_ref());
    let role_name = book
        .get(&who.role)
        .map_or_else(|| who.role.clone(), |r| r.name);
    json_response(
        200,
        &json!({ "user": {
            "id": who.id,
            "username": who.username,
            "role": who.role,
            "servers": who.servers,
            "serverRoles": who.server_roles,
            "permissions": permissions,
            "serverPermissions": per_server,
            "roleName": role_name,
        }}),
    )
}

/// `GET /api/auth/preferences`
pub async fn preferences(State(state): State<Arc<AppState>>, caller: Caller) -> Response {
    let who = match require_viewer(&state, &caller) {
        Ok(who) => who,
        Err(res) => return res,
    };
    let prefs = state.users_read().get_preferences(&who.id);
    json_response(200, &json!({ "prefs": prefs }))
}

/// `PUT /api/auth/preferences`
pub async fn set_preferences(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let who = match require_viewer(&state, &caller) {
        Ok(who) => who,
        Err(res) => return res,
    };
    let wanted: Map<String, Value> = json_body(&body);
    let result = state.users_write().set_preferences(&who.id, &wanted);
    match result {
        Ok(prefs) => json_response(200, &json!({ "prefs": prefs })),
        Err(err) => error_response(400, &err.to_string(), None),
    }
}

/// `POST /api/auth/change-password`
pub async fn change_password(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    body: Bytes,
) -> Response {
    change_password_as(state, caller, body, "panel").await
}

/// The change of password, with the fresh sign-in recorded as `via` (the community listener records its own).
pub(crate) async fn change_password_as(
    state: Arc<AppState>,
    caller: Caller,
    body: Bytes,
    via: &str,
) -> Response {
    let who = match require_viewer(&state, &caller) {
        Ok(who) => who,
        Err(res) => return res,
    };
    if let Some(res) = rate_limited(&state.password_limiter, &caller.ip, &who.id) {
        return res;
    }
    let body = json_body(&body);
    let current = body
        .get("currentPassword")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let wanted = body
        .get("newPassword")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let Some(user) = state.users_read().get_by_id(&who.id) else {
        return error_response(401, "Not signed in.", None);
    };
    let hash = if user.disabled {
        password::dummy_hash().to_string()
    } else {
        user.password_hash.clone()
    };
    if !check_password(current, hash).await || user.disabled {
        state.password_limiter.record_failure(&caller.ip, &who.id);
        return error_response(403, "Your current password is incorrect.", None);
    }
    state.password_limiter.clear(&who.id);

    if let Some(problem) = password::problem(&wanted, &user.username) {
        return error_response(400, &problem, None);
    }
    let new_hash = match tokio::task::spawn_blocking(move || password::hash(&wanted)).await {
        Ok(Ok(hash)) => hash,
        Ok(Err(message)) => return error_response(400, &message, None),
        Err(_) => return error_response(500, "Couldn't change the password.", None),
    };
    let updated = state.users_write().set_password_hash(&who.id, &new_hash);
    let updated = match updated {
        Ok(user) => user,
        Err(err) => return error_response(400, &err.to_string(), None),
    };

    // Every other sign-in ended with the old password; this one carries on under a fresh token.
    match state.sessions.revoke_user_sessions(&who.id, Some(&who.sid)) {
        Ok(ids) => state.sessions_ended(&ids),
        Err(err) => tracing::warn!("couldn't end the other sign-ins: {err}"),
    }
    let now = now_ms();
    let cookie = match crate::identity::issue_session(&state, &updated, &caller.facts(), via, now) {
        Ok((cookie, _)) => cookie,
        Err(err) => {
            tracing::error!("couldn't record a sign-in: {err}");
            return error_response(500, "Couldn't start a session.", None);
        }
    };
    match state.sessions.revoke(&who.sid) {
        Ok(ids) => state.sessions_ended(&ids),
        Err(err) => tracing::warn!("couldn't end the old sign-in: {err}"),
    }
    record(
        &state.audit,
        "auth.password_changed",
        "info",
        &format!(
            "{} ({}) changed their own password.",
            who.username, who.role
        ),
        &[("user", &who.username), ("ip", &caller.ip)],
    );
    with_cookie(json_response(200, &json!({ "success": true })), &cookie)
}
