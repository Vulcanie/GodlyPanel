//! First-run setup. The daemon answers the status check itself, keeps the setup pages to the machine they run on, and signs people
//! in after the Node app has created the account (the Node app writes no sign-ins behind the daemon, ADR-010).

use std::sync::Arc;

use axum::body::{self, Body};
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, Method};
use axum::middleware::Next;
use axum::response::Response;
use serde_json::{json, Value};

use super::{error_response, json_response, Caller};
use crate::identity::{header_str, issue_session, now_ms, peer_ip, RequestFacts};
use crate::state::AppState;

/// The setup pages only the computer running the panel may use.
const LOCAL_ONLY: [&str; 3] = [
    "/api/setup/folder-defaults",
    "/api/setup/check-folder",
    "/api/setup/admin",
];
/// Answers from the Node app that mean "you are signed in now".
const SIGNS_IN: [&str; 2] = ["/api/setup/admin", "/api/auth/join"];
/// The largest answer that is looked at for a sign-in.
const MAX_ANSWER: usize = 64 * 1024;

/// Whether the address is this computer.
pub fn is_loopback(ip: &str) -> bool {
    ip == "127.0.0.1" || ip == "::1"
}

/// The refusal for a setup page asked for from another computer.
pub fn loopback_guard(ip: &str) -> Option<Response> {
    if is_loopback(ip) {
        return None;
    }
    Some(error_response(
        403,
        "Initial setup can only be completed on the computer running GodlyPanel.",
        Some("setup_local_only"),
    ))
}

/// `GET /api/setup/status`
pub async fn status(State(state): State<Arc<AppState>>, _caller: Caller) -> Response {
    let required = state.users_read().needs_setup();
    json_response(200, &json!({ "setupRequired": required }))
}

/// The gate for the panel owner: the setup pages stay local. Nothing is proxied, so no cookie needs swapping (the accounts area issues the session itself).
pub async fn setup_gate_local(req: Request, next: Next) -> Response {
    if LOCAL_ONLY.contains(&req.uri().path()) {
        if let Some(refusal) = loopback_guard(&peer_ip(&req)) {
            return refusal;
        }
    }
    next.run(req).await
}

/// Middleware in front of the proxy: keeps the setup pages local, and swaps the Node app's sign-in cookie for one the daemon issued.
pub async fn setup_gate(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let local_only = LOCAL_ONLY.contains(&path.as_str());
    let signs_in = req.method() == Method::POST && SIGNS_IN.contains(&path.as_str());
    if !local_only && !signs_in {
        return next.run(req).await;
    }
    let ip = peer_ip(&req);
    if local_only {
        if let Some(refusal) = loopback_guard(&ip) {
            return refusal;
        }
    }
    if !signs_in {
        return next.run(req).await;
    }

    let h = req.headers();
    let cookie = header_str(h, "cookie").map(str::to_string);
    let proto = header_str(h, "x-forwarded-proto").map(str::to_string);
    let cf_ray = header_str(h, "cf-ray").map(str::to_string);
    let agent = header_str(h, "user-agent").unwrap_or("").to_string();

    let res = next.run(req).await;
    if res.status() != 200 {
        return res;
    }
    let (mut parts, body) = res.into_parts();
    let Ok(bytes) = body::to_bytes(body, MAX_ANSWER).await else {
        return error_response(502, "The panel backend is not reachable.", None);
    };
    let name = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v.pointer("/user/username")?.as_str().map(str::to_string));
    if let Some(name) = name {
        let user = state.users_read().get_by_username(&name);
        if let Some(user) = user {
            let facts = RequestFacts {
                cookie: cookie.as_deref(),
                forwarded_proto: proto.as_deref(),
                cf_ray: cf_ray.as_deref(),
                ip: &ip,
                user_agent: &agent,
            };
            match issue_session(&state, &user, &facts, "panel", now_ms()) {
                Ok((set_cookie, _)) => {
                    let others: Vec<HeaderValue> = parts
                        .headers
                        .get_all(header::SET_COOKIE)
                        .iter()
                        .filter(|v| !v.as_bytes().starts_with(b"gp_session="))
                        .cloned()
                        .collect();
                    parts.headers.remove(header::SET_COOKIE);
                    for v in others {
                        parts.headers.append(header::SET_COOKIE, v);
                    }
                    if let Ok(v) = HeaderValue::from_str(&set_cookie) {
                        parts.headers.append(header::SET_COOKIE, v);
                    }
                }
                Err(err) => tracing::error!("couldn't record a sign-in: {err}"),
            }
        }
    }
    parts.headers.remove(header::TRANSFER_ENCODING);
    parts
        .headers
        .insert(header::CONTENT_LENGTH, HeaderValue::from(bytes.len()));
    Response::from_parts(parts, Body::from(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_computer_is_local() {
        assert!(is_loopback("127.0.0.1"));
        assert!(is_loopback("::1"));
        assert!(!is_loopback("192.168.1.5"));
        assert!(loopback_guard("10.0.0.2").is_some());
        assert!(loopback_guard("127.0.0.1").is_none());
    }
}
