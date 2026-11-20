//! The routes the daemon answers itself (ADR-010). Everything else goes on to the Node app through the proxy.
#![allow(clippy::result_large_err)]

pub(crate) mod auth;
pub(crate) mod sessions;
mod setup;

use std::convert::Infallible;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::{header, HeaderValue};
use axum::response::Response;
use axum::routing::{delete, get, post};
use axum::Router;
use serde_json::{json, Map, Value};
use std::net::SocketAddr;

use crate::audit::{one_line, AuditLog};
use crate::identity::{header_str, Auth, Identity, RequestFacts};
use crate::lan_only::normalise_ip;
use crate::state::AppState;

pub use setup::{loopback_guard, setup_gate, setup_gate_local};

/// Who is asking and from where, taken from the request head.
#[derive(Debug, Clone)]
pub struct Caller {
    /// The signed-in account, if any.
    pub identity: Option<Identity>,
    /// The caller's address.
    pub ip: String,
    /// The request path.
    pub path: String,
    cookie: Option<String>,
    forwarded_proto: Option<String>,
    cf_ray: Option<String>,
    /// The `User-Agent` header.
    pub user_agent: String,
}

impl Caller {
    /// What the sign-in helpers need to know about the request.
    pub fn facts(&self) -> RequestFacts<'_> {
        RequestFacts {
            cookie: self.cookie.as_deref(),
            forwarded_proto: self.forwarded_proto.as_deref(),
            cf_ray: self.cf_ray.as_deref(),
            ip: &self.ip,
            user_agent: &self.user_agent,
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Caller, Infallible> {
        let h = &parts.headers;
        let text = |name: &str| header_str(h, name).map(str::to_string);
        Ok(Caller {
            identity: parts.extensions.get::<Auth>().and_then(|a| a.0.clone()),
            ip: parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| normalise_ip(&c.0.ip().to_string()))
                .unwrap_or_default(),
            path: parts.uri.path().to_string(),
            cookie: text("cookie"),
            forwarded_proto: text("x-forwarded-proto"),
            cf_ray: text("cf-ray"),
            user_agent: text("user-agent").unwrap_or_default(),
        })
    }
}

/// A JSON response.
pub fn json_response(status: u16, body: &Value) -> Response {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Body::from(bytes))
        .unwrap_or_default()
}

/// `{error}` or `{error, code}`.
pub fn error_response(status: u16, message: &str, code: Option<&str>) -> Response {
    let body = match code {
        Some(code) => json!({ "error": message, "code": code }),
        None => json!({ "error": message }),
    };
    json_response(status, &body)
}

/// Adds a `Set-Cookie` header.
pub fn with_cookie(mut res: Response, cookie: &str) -> Response {
    if let Ok(v) = HeaderValue::from_str(cookie) {
        res.headers_mut().append(header::SET_COOKIE, v);
    }
    res
}

/// Adds a header.
pub fn with_header(mut res: Response, name: header::HeaderName, value: &str) -> Response {
    if let Ok(v) = HeaderValue::from_str(value) {
        res.headers_mut().insert(name, v);
    }
    res
}

/// The body as a JSON object; anything else is an empty one.
pub fn json_body(bytes: &Bytes) -> Map<String, Value> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// `String(value ?? "")`.
pub fn js_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(_) => "[object Object]".into(),
    }
}

/// Whether a JSON value is truthy the way JavaScript sees it.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(_) => true,
    }
}

const UNAUTHENTICATED: &str = "Sign in required.";
const FORBIDDEN: &str = "You don't have access to that.";

/// Any signed-in account whose role exists.
pub fn require_viewer(state: &AppState, caller: &Caller) -> Result<Identity, Response> {
    let Some(identity) = caller.identity.clone() else {
        return Err(error_response(
            401,
            UNAUTHENTICATED,
            Some("unauthenticated"),
        ));
    };
    if !state.roles().is_known(&identity.role) {
        return Err(error_response(403, FORBIDDEN, Some("forbidden")));
    }
    Ok(identity)
}

/// A signed-in administrator.
pub fn require_admin(caller: &Caller) -> Result<Identity, Response> {
    match &caller.identity {
        None => Err(error_response(
            401,
            UNAUTHENTICATED,
            Some("unauthenticated"),
        )),
        Some(id) if id.role == "admin" => Ok(id.clone()),
        Some(_) => Err(error_response(403, FORBIDDEN, Some("forbidden"))),
    }
}

/// The ISO time for the activity log.
fn plain(pairs: &[(&str, &str)]) -> Map<String, Value> {
    crate::audit::data(pairs)
}

/// Records a change made through a route this daemon owns, as the Node app does for the ones it owns: once the answer is known,
/// for signed-in callers, skipping a missing thing or a typo (a 4xx other than 403).
pub fn finish_admin(
    state: &AppState,
    caller: &Caller,
    method: &str,
    route: &str,
    what: &str,
    res: Response,
) -> Response {
    let Some(who) = &caller.identity else {
        return res;
    };
    let status = res.status().as_u16();
    if (400..500).contains(&status) && status != 403 {
        return res;
    }
    let refused = status == 403;
    let failed = status >= 500;
    let route = if refused {
        one_line(&caller.path, 80)
    } else {
        route.to_string()
    };
    let suffix = if refused {
        " (refused)".to_string()
    } else if failed {
        format!(" (failed, {status})")
    } else {
        String::new()
    };
    let mut data = Map::new();
    data.insert("user".into(), Value::from(who.username.as_str()));
    data.insert("role".into(), Value::from(who.role.as_str()));
    data.insert("method".into(), Value::from(method));
    data.insert("route".into(), Value::from(route));
    data.insert("status".into(), Value::from(status));
    data.insert("ip".into(), Value::from(caller.ip.as_str()));
    let level = if failed {
        "error"
    } else if refused {
        "warn"
    } else {
        "info"
    };
    state.audit.record(
        crate::identity::now_ms(),
        "admin.action",
        level,
        &format!("{} ({}): {what}{suffix}", who.username, who.role),
        Some(data),
    );
    res
}

/// A `{user, ip}` or similar audit helper shared by the sign-in routes.
fn record(audit: &AuditLog, kind: &str, level: &str, message: &str, pairs: &[(&str, &str)]) {
    audit.record(
        crate::identity::now_ms(),
        kind,
        level,
        message,
        Some(plain(pairs)),
    );
}

/// The routes this daemon owns. Merge them in front of the proxy catch-all.
pub fn owned_routes(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/auth/login", post(auth::login))
        .route("/api/auth/logout", post(auth::logout))
        .route("/api/auth/me", get(auth::me))
        .route(
            "/api/auth/preferences",
            get(auth::preferences).put(auth::set_preferences),
        )
        .route("/api/auth/change-password", post(auth::change_password))
        .route("/api/auth/sessions", get(sessions::own))
        .route(
            "/api/auth/sessions/revoke-others",
            post(sessions::revoke_others),
        )
        .route("/api/auth/sessions/{id}", delete(sessions::revoke_own))
        .route("/api/users/sessions", get(sessions::all))
        .route("/api/users/sessions/{id}", delete(sessions::revoke_any))
        .route(
            "/api/users/{id}/sessions",
            delete(sessions::revoke_for_user),
        )
        .route("/api/setup/status", get(setup::status))
        .with_state(state)
}
