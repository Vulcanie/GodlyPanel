//! Node's `auditActions` for this area: every change made through these routes is one line in the activity log, once the answer
//! is known (who, what, and how it went; never what was typed).

use std::sync::Arc;

use axum::extract::{FromRequestParts, MatchedPath, RawPathParams, Request, State};
use axum::middleware::Next;
use axum::response::Response;

use crate::audit::one_line;
use crate::panel::PanelHost;
use crate::routes::{finish_admin, Caller};

/// What a request did, in words (the rules of Node's `describe` that fall in this area).
fn describe(method: &str, route: &str, server: &str, action: &str) -> String {
    let s = one_line(server, 60);
    match (method, route) {
        ("POST", "/control/:serverName/:action") => {
            let verb = match action {
                "start" => "started".to_string(),
                "stop" => "stopped".to_string(),
                "restart" => "restarted".to_string(),
                "update" => "updated".to_string(),
                "update-reboot" => "updated and restarted".to_string(),
                "kill" => "force-stopped".to_string(),
                other => format!("ran \"{}\" on", one_line(other, 20)),
            };
            format!("{verb} {s}")
        }
        ("PUT", "/server/:serverName/session") => format!("changed the session text of {s}"),
        ("DELETE", "/server/:serverName") => format!("deleted the server {s}"),
        _ => {
            let name = if s.is_empty() { "?" } else { s.as_str() };
            format!("{method} {}", route.replace(":serverName", name))
        }
    }
}

/// Middleware for the routes of this area (added with `route_layer`, so the matched pattern is known).
pub async fn audit(State(host): State<Arc<PanelHost>>, req: Request, next: Next) -> Response {
    let method = req.method().as_str().to_string();
    if !matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE") {
        return next.run(req).await;
    }
    let Some(pattern) = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_string())
    else {
        return next.run(req).await;
    };
    let (mut parts, body) = req.into_parts();
    let Ok(caller) = Caller::from_request_parts(&mut parts, &()).await;
    let (mut server, mut action) = (String::new(), String::new());
    if let Ok(params) = RawPathParams::from_request_parts(&mut parts, &()).await {
        for (key, value) in &params {
            match key {
                "serverName" => server = value.to_string(),
                "action" => action = value.to_string(),
                _ => {}
            }
        }
    }
    let res = next.run(Request::from_parts(parts, body)).await;
    let route = pattern
        .strip_prefix("/api")
        .unwrap_or(&pattern)
        .replace('{', ":")
        .replace('}', "");
    let what = describe(&method, &route, &server, &action);
    finish_admin(&host.state, &caller, &method, &route, &what, res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_was_done() {
        assert_eq!(
            describe("POST", "/control/:serverName/:action", "Valheim", "kill"),
            "force-stopped Valheim"
        );
        assert_eq!(
            describe("POST", "/control/:serverName/:action", "Valheim", "dance"),
            "ran \"dance\" on Valheim"
        );
        assert_eq!(
            describe("PUT", "/server/:serverName/session", "Valheim", ""),
            "changed the session text of Valheim"
        );
        assert_eq!(
            describe("PUT", "/server/:serverName/tags", "Valheim", ""),
            "PUT /server/Valheim/tags"
        );
    }
}
