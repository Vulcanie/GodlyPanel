//! First-run setup. The daemon answers the status check itself and keeps the setup pages to the machine they run on.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use serde_json::json;

use super::{error_response, json_response, Caller};
use crate::identity::peer_ip;
use crate::state::AppState;

/// The setup pages only the computer running the panel may use.
const LOCAL_ONLY: [&str; 3] = [
    "/api/setup/folder-defaults",
    "/api/setup/check-folder",
    "/api/setup/admin",
];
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

/// The gate in front of the routes: the setup pages stay on the computer running the panel.
pub async fn setup_gate_local(req: Request, next: Next) -> Response {
    if LOCAL_ONLY.contains(&req.uri().path()) {
        if let Some(refusal) = loopback_guard(&peer_ip(&req)) {
            return refusal;
        }
    }
    next.run(req).await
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
