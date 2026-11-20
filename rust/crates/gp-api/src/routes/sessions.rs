//! Who is signed in: your own sign-ins under `/api/auth/sessions`, and the administrator's view under `/api/users`.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::Response;
use gp_auth::sessions::{AccountState, Listed};
use gp_auth::users::iso_from_millis;
use serde_json::{json, Value};

use super::{error_response, finish_admin, json_response, require_admin, require_viewer, Caller};
use crate::audit::one_line;
use crate::identity::now_ms;
use crate::state::AppState;

/// "Chrome on Windows", from the browser's own description of itself. The checks are ordered; the order matters.
pub fn device_name(user_agent: &str) -> String {
    let ua = user_agent;
    let app = if ua.contains("Electron/") {
        "The GodlyPanel app"
    } else if ua.contains("Edg/") {
        "Edge"
    } else if ua.contains("OPR/") {
        "Opera"
    } else if ua.contains("Firefox/") {
        "Firefox"
    } else if ua.contains("Chrome/") {
        "Chrome"
    } else if ua.contains("Safari/") {
        "Safari"
    } else {
        "A browser"
    };
    let os = if ua.contains("Windows") {
        "Windows"
    } else if ua.contains("Android") {
        "Android"
    } else if ua.contains("iPhone") || ua.contains("iPad") {
        "iOS"
    } else if ua.contains("Mac OS X") || ua.contains("Macintosh") {
        "macOS"
    } else if ua.contains("Linux") {
        "Linux"
    } else {
        ""
    };
    if os.is_empty() {
        app.to_string()
    } else {
        format!("{app} on {os}")
    }
}

/// What the interface is told about one sign-in. The id is what ends it; the token itself is never shown.
fn present(listed: &Listed, current: &str) -> Value {
    let s = &listed.session;
    json!({
        "id": s.id,
        "username": s.username,
        "role": listed.role,
        "current": s.id == current,
        "device": device_name(&s.user_agent),
        "ip": s.ip,
        "via": s.via,
        "createdAt": iso_from_millis(s.created_at),
        "lastSeen": iso_from_millis(s.last_seen),
        "expiresAt": iso_from_millis(s.expires_at),
    })
}

/// The live sign-ins, for one account or for everyone.
fn live(state: &AppState, user_id: Option<&str>) -> Vec<Listed> {
    let users = state.users_read();
    let lookup = |id: &str| {
        users.get_by_id(id).map(|u| AccountState {
            role: u.role,
            disabled: u.disabled,
            session_version: u.session_version,
        })
    };
    match state.sessions.list(user_id, lookup, now_ms()) {
        Ok(listing) => listing.sessions,
        Err(err) => {
            tracing::warn!("couldn't list sign-ins: {err}");
            Vec::new()
        }
    }
}

fn not_found(what: &str) -> Response {
    error_response(404, what, Some("not_found"))
}

fn ended(state: &AppState, ids: Result<Vec<String>, gp_core::error::Error>) -> Vec<String> {
    let ids = ids.unwrap_or_else(|err| {
        tracing::warn!("couldn't end sign-ins: {err}");
        Vec::new()
    });
    state.sessions_ended(&ids);
    ids
}

/// `GET /api/auth/sessions`
pub async fn own(State(state): State<Arc<AppState>>, caller: Caller) -> Response {
    let who = match require_viewer(&state, &caller) {
        Ok(who) => who,
        Err(res) => return res,
    };
    let sessions: Vec<Value> = live(&state, Some(&who.id))
        .iter()
        .map(|l| present(l, &who.sid))
        .collect();
    json_response(200, &json!({ "sessions": sessions }))
}

/// `POST /api/auth/sessions/revoke-others`
pub async fn revoke_others(State(state): State<Arc<AppState>>, caller: Caller) -> Response {
    let res = match require_viewer(&state, &caller) {
        Ok(who) => {
            let ids = ended(
                &state,
                state.sessions.revoke_user_sessions(&who.id, Some(&who.sid)),
            );
            json_response(200, &json!({ "revoked": ids.len() }))
        }
        Err(res) => res,
    };
    finish_admin(
        &state,
        &caller,
        "POST",
        "/auth/sessions/revoke-others",
        "signed out everywhere else",
        res,
    )
}

/// `DELETE /api/auth/sessions/{id}`
pub async fn revoke_own(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Path(id): Path<String>,
) -> Response {
    let res = match require_viewer(&state, &caller) {
        Ok(who) => {
            if live(&state, Some(&who.id))
                .iter()
                .any(|l| l.session.id == id)
            {
                ended(&state, state.sessions.revoke(&id));
                json_response(
                    200,
                    &json!({ "success": true, "wasThisOne": id == who.sid }),
                )
            } else {
                not_found("That sign-in doesn't exist any more.")
            }
        }
        Err(res) => res,
    };
    finish_admin(
        &state,
        &caller,
        "DELETE",
        "/auth/sessions/:id",
        "ended one of their own sign-ins",
        res,
    )
}

/// `GET /api/users/sessions`
pub async fn all(State(state): State<Arc<AppState>>, caller: Caller) -> Response {
    let who = match require_admin(&caller) {
        Ok(who) => who,
        Err(res) => return res,
    };
    let sessions: Vec<Value> = live(&state, None)
        .iter()
        .map(|l| present(l, &who.sid))
        .collect();
    json_response(200, &json!({ "sessions": sessions }))
}

/// `DELETE /api/users/sessions/{id}`
pub async fn revoke_any(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Path(id): Path<String>,
) -> Response {
    let res = match require_admin(&caller) {
        Ok(_) => {
            if live(&state, None).iter().any(|l| l.session.id == id) {
                ended(&state, state.sessions.revoke(&id));
                json_response(200, &json!({ "success": true }))
            } else {
                not_found("That sign-in doesn't exist any more.")
            }
        }
        Err(res) => res,
    };
    finish_admin(
        &state,
        &caller,
        "DELETE",
        "/users/sessions/:id",
        "ended someone's sign-in",
        res,
    )
}

/// `DELETE /api/users/{id}/sessions`
pub async fn revoke_for_user(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    Path(id): Path<String>,
) -> Response {
    let target = state.users_read().get_by_id(&id);
    let name = target.as_ref().map_or_else(
        || format!("account {}", one_line(&id, 12)),
        |u| u.username.clone(),
    );
    let res = match require_admin(&caller) {
        Ok(who) => {
            if target.is_none() {
                not_found("That account doesn't exist.")
            } else {
                let keep = (id == who.id).then_some(who.sid.as_str());
                let ids = ended(&state, state.sessions.revoke_user_sessions(&id, keep));
                json_response(200, &json!({ "revoked": ids.len() }))
            }
        }
        Err(res) => res,
    };
    finish_admin(
        &state,
        &caller,
        "DELETE",
        "/users/:id/sessions",
        &format!("signed {name} out everywhere"),
        res,
    )
}

#[cfg(test)]
mod tests {
    use super::device_name;

    #[test]
    fn names_match_the_node_helper() {
        assert_eq!(
            device_name("Mozilla/5.0 (Windows NT 10.0) Chrome/120 Safari/537 Edg/120"),
            "Edge on Windows"
        );
        assert_eq!(
            device_name("Mozilla/5.0 (X11; Linux x86_64) Firefox/120"),
            "Firefox on Linux"
        );
        assert_eq!(device_name("curl/8"), "A browser");
        assert_eq!(
            device_name("Electron/30 Windows"),
            "The GodlyPanel app on Windows"
        );
    }
}
