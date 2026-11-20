//! Who may use the routes of this part: Node's `requireRole("admin")`, `requireOperator` and `requirePermission`. The
//! players area has the same rules over its own host; these are the panel-host copies.

use axum::response::Response;
use serde_json::Value;

use crate::access::RoleBook;
use crate::identity::Identity;
use crate::panel::PanelHost;
use crate::routes::{error_response, require_admin, Caller};

/// The server's name as its record gives it.
pub fn name_of(server: &Value) -> String {
    server
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Node's `router.param("serverName")`: the record, or a 404 with no code.
#[allow(clippy::result_large_err)]
pub async fn server_or_404(host: &PanelHost, name: &str) -> Result<Value, Response> {
    host.content
        .servers
        .get(name)
        .await
        .ok_or_else(|| error_response(404, "Server not found", None))
}

/// Node's `requireRole("admin")`, then the server lookup.
#[allow(clippy::result_large_err)]
pub async fn admin_and_server(
    host: &PanelHost,
    caller: &Caller,
    name: &str,
) -> Result<Value, Response> {
    require_admin(caller)?;
    server_or_404(host, name).await
}

/// Node's `requireOperator`, then the server lookup, then `requirePermission` for that server (Express runs them in this order).
#[allow(clippy::result_large_err)]
pub async fn operator_and_server(
    host: &PanelHost,
    caller: &Caller,
    name: &str,
    permission: &str,
) -> Result<Value, Response> {
    let identity = require_operator(host, caller)?;
    let server = server_or_404(host, name).await?;
    require_permission(host, &identity, &name_of(&server), permission)?;
    Ok(server)
}

/// Node's `requireOperator`: signed in, and the role grants something.
#[allow(clippy::result_large_err)]
pub fn require_operator(host: &PanelHost, caller: &Caller) -> Result<Identity, Response> {
    let identity = caller
        .identity
        .clone()
        .ok_or_else(|| error_response(401, "Sign in required.", Some("unauthenticated")))?;
    let book = host.state.roles();
    if !operates_somewhere(&book, &identity) {
        return Err(error_response(
            403,
            "You don't have access to that.",
            Some("forbidden"),
        ));
    }
    Ok(identity)
}

/// Node's `operatesSomewhere`: the role grants something, or a per-server role does (never the `admin` entry).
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

/// The role that applies on a server: a per-server role when one is set, except `admin` (Node's `roleIdFor`).
pub fn role_for<'a>(identity: &'a Identity, server: &str) -> &'a str {
    identity
        .server_roles
        .as_ref()
        .and_then(|roles| roles.get(server))
        .filter(|role| role.as_str() != "admin")
        .map_or(identity.role.as_str(), String::as_str)
}

/// Node's `requirePermission` for a route with a server: the permission for that server's role, then the server limit.
#[allow(clippy::result_large_err)]
pub fn require_permission(
    host: &PanelHost,
    identity: &Identity,
    server: &str,
    permission: &str,
) -> Result<(), Response> {
    if !host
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
