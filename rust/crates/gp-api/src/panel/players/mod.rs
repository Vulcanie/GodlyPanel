//! Panel area: players (ADR-017). Ported from Node's `routes/operations.js` (the player and network routes), `routes/api.js`
//! (the ports and the RCON password) and `routes/serverWindowRoutes.js`, with the services behind them: `playerAdmin`,
//! `playerTracker`, `playerStats`, `serverPorts`, `firewallCheck`, `rconRotation` and `serverWindows`.
//!
//! The player routes sit behind Node's `requireOperator` and then the route's permission; the ports, window and RCON routes
//! are the administrator's. Both check the server's name first (Node's `router.param`), so an unknown server is a 404.

mod admin;
mod games;
mod lists;
mod network;
pub(crate) mod ports;
mod rotation;
mod stats;
mod tracker;
mod window;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::Router;
use gp_process::activity::{Activity, ActivityEvent, Level};
use gp_process::poll::Status;
use gp_process::state as proc_state;
use serde_json::{json, Value};

use super::PanelHost;
use crate::identity::Identity;
use crate::ops_routes::adapters::activity_listener;
use crate::routes::{error_response, require_admin, Caller};

pub(crate) use network::firewall_report;
pub use tracker::Tracker;

/// What the area's routes share: the panel host, the activity log writer and the player tracker.
pub struct PlayersHost {
    pub panel: Arc<PanelHost>,
    pub activity: Activity,
    pub tracker: Arc<Tracker>,
    /// The last read of Windows Firewall, with when it was read (Node's 30-second cache).
    pub firewall: std::sync::Mutex<Option<(std::time::Instant, Vec<Value>)>>,
}

impl PlayersHost {
    pub(crate) fn new(panel: Arc<PanelHost>) -> PlayersHost {
        let log = panel
            .state
            .dirs
            .data_dir
            .join("state")
            .join("activity.jsonl");
        let activity = Activity::new(log, Some(activity_listener(panel.process.clone())));
        let tracker = shared_tracker(&panel);
        PlayersHost {
            panel,
            activity,
            tracker,
            firewall: std::sync::Mutex::new(None),
        }
    }
}

/// The tracker every part of the area shares: made once, by whichever of `start` and `routes` runs first.
fn shared_tracker(panel: &PanelHost) -> Arc<Tracker> {
    if let Some(tracker) = panel.get::<Tracker>() {
        return tracker;
    }
    let tracker = Arc::new(Tracker::new(
        panel.state.dirs.data_dir.join("state").join("players"),
    ));
    panel.provide(tracker.clone());
    tracker
}

/// The routes of this area, merged in front of the 404.
pub fn routes(host: Arc<PanelHost>) -> Router {
    let p = Arc::new(PlayersHost::new(host.clone()));
    host.provide(p.clone());
    Router::new()
        .route("/api/server/{serverName}/players", get(admin::players))
        .route(
            "/api/server/{serverName}/player-admin",
            get(admin::player_admin),
        )
        .route("/api/server/{serverName}/players/kick", post(admin::kick))
        .route("/api/server/{serverName}/players/ban", post(admin::ban))
        .route("/api/server/{serverName}/players/unban", post(admin::unban))
        .route(
            "/api/server/{serverName}/player-lists/{list}",
            post(admin::add_to_list),
        )
        .route(
            "/api/server/{serverName}/player-lists/admins/{player}/level",
            put(admin::set_level),
        )
        .route(
            "/api/server/{serverName}/player-lists/{list}/{player}",
            delete(admin::remove_from_list),
        )
        .route("/api/server/{serverName}/player-stats", get(stats::show))
        .route("/api/server/{serverName}/network", get(network::show))
        .route(
            "/api/server/{serverName}/network/firewall-rule",
            post(network::add_rule),
        )
        .route("/api/ports", get(ports::overview))
        .route(
            "/api/server/{serverName}/ports",
            get(ports::show).put(ports::apply),
        )
        .route(
            "/api/server/{serverName}/ports/check",
            post(ports::check_ports),
        )
        .route(
            "/api/server/{serverName}/rcon-password/rotation",
            get(rotation::describe),
        )
        .route(
            "/api/server/{serverName}/rcon-password/rotate",
            post(rotation::rotate),
        )
        .route("/api/server/{serverName}/window", get(window::show))
        .route(
            "/api/server/{serverName}/window-mode",
            axum::routing::put(window::set_mode),
        )
        .route(
            "/api/server/{serverName}/windows/{action}",
            post(window::hide_or_show),
        )
        .with_state(p)
}

/// Background work of this area: the player tracker, which notes who joins and leaves every few seconds.
pub fn start(host: &Arc<PanelHost>) {
    let tracker = shared_tracker(host);
    tracker::spawn(host.clone(), tracker);
}

// ---- who may do what ------------------------------------------------------------

/// Node's `operatesSomewhere`: the role grants something, or a per-server role does (never the `admin` entry).
fn operates_somewhere(book: &crate::access::RoleBook, identity: &Identity) -> bool {
    if !book.permission_names(&identity.role).is_empty() {
        return true;
    }
    identity
        .server_roles
        .iter()
        .flatten()
        .any(|(_, role)| role != "admin" && !book.permission_names(role).is_empty())
}

/// The role that applies to an account on a server: a per-server role when one is set, except `admin` (Node's `roleIdFor`).
pub(crate) fn role_for<'a>(identity: &'a Identity, server: &str) -> &'a str {
    identity
        .server_roles
        .as_ref()
        .and_then(|roles| roles.get(server))
        .filter(|role| role.as_str() != "admin")
        .map_or(identity.role.as_str(), String::as_str)
}

fn forbidden() -> Response {
    error_response(403, "You don't have access to that.", Some("forbidden"))
}

/// Node's `requireOperator`: signed in, and the role grants something.
#[allow(clippy::result_large_err)]
pub(crate) fn require_operator(host: &PlayersHost, caller: &Caller) -> Result<Identity, Response> {
    let identity = caller
        .identity
        .clone()
        .ok_or_else(|| error_response(401, "Sign in required.", Some("unauthenticated")))?;
    let book = host.panel.state.roles();
    if !operates_somewhere(&book, &identity) {
        return Err(forbidden());
    }
    Ok(identity)
}

/// Node's `requirePermission` for a route with a server: the permission for that server's role, then the server limit.
#[allow(clippy::result_large_err)]
pub(crate) fn require_permission(
    host: &PlayersHost,
    identity: &Identity,
    server: &str,
    permission: &str,
) -> Result<(), Response> {
    if !host
        .panel
        .state
        .roles()
        .can(role_for(identity, server), permission)
    {
        return Err(forbidden());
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

/// Node's `router.param("serverName")`: the server's record, or a 404 with no code.
#[allow(clippy::result_large_err)]
pub(crate) async fn server_of(host: &PlayersHost, name: &str) -> Result<Value, Response> {
    host.panel
        .content
        .servers
        .get(name)
        .await
        .ok_or_else(|| error_response(404, "Server not found", None))
}

/// The server's name as its record gives it.
pub(crate) fn name_of(server: &Value) -> String {
    server
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Node's `requireRole("admin")` for the administrator's routes: the caller first, then the server.
#[allow(clippy::result_large_err)]
pub(crate) async fn admin_and_server(
    host: &PlayersHost,
    caller: &Caller,
    name: &str,
) -> Result<Value, Response> {
    require_admin(caller)?;
    server_of(host, name).await
}

/// Node's `canAccessServer`-free `can(user, permission)`: the role alone, with no server (for flags the page reads).
pub(crate) fn role_can(host: &PlayersHost, identity: &Identity, permission: &str) -> bool {
    host.panel.state.roles().can(&identity.role, permission)
}

// ---- the running state and the console ---------------------------------------------

/// Node's `isServerRunning` (the daemon's answer): the poller's reading, confirmed by a fresh probe, or the program still alive.
pub(crate) async fn is_running(host: &PlayersHost, entry: &gp_process::entry::ServerEntry) -> bool {
    let engine = &host.panel.process.engine;
    let polled = host
        .panel
        .process
        .poller
        .status(&entry.name)
        .is_some_and(|s| s.online);
    let seen_online = polled
        && gp_process::poll::probe(engine, entry, proc_state::shared_snapshot())
            .await
            .online;
    proc_state::is_server_running(engine, entry, seen_online).await
        || (polled && proc_state::is_program_alive(engine, entry, false).await == Some(true))
}

/// Node's `isFullyStopped` (the daemon's answer).
pub(crate) async fn is_fully_stopped(
    host: &PlayersHost,
    entry: &gp_process::entry::ServerEntry,
) -> bool {
    proc_state::is_fully_stopped(&host.panel.process.engine, entry).await
}

/// The engine's view of a server, read from the same record the panel keeps.
pub(crate) fn entry_of(server: &Value) -> Option<gp_process::entry::ServerEntry> {
    serde_json::from_value(server.clone()).ok()
}

/// The status the poller last reported for a server, if it has one.
pub(crate) fn status_of(host: &PlayersHost, name: &str) -> Option<Status> {
    host.panel.process.poller.status(name)
}

/// Writes one line to the activity log, with a live copy for the panel (Node's `logActivity`).
pub(crate) fn log(
    host: &PlayersHost,
    kind: &str,
    server: Option<&str>,
    level: Level,
    message: String,
    data: Option<Value>,
) {
    host.activity.log(ActivityEvent {
        kind: kind.to_string(),
        server: server.map(str::to_string),
        level,
        message,
        data,
    });
}

/// Node's `audit()` in `playerAdmin.js`: the message gets the actor's name in front, the data carries the actor too.
pub(crate) fn audit(
    host: &PlayersHost,
    server: &str,
    actor: Option<&str>,
    kind: &str,
    message: &str,
    data: Value,
) {
    let prefix = actor.map(|a| format!("{a}: ")).unwrap_or_default();
    let mut merged = serde_json::Map::new();
    merged.insert("actor".into(), actor.map_or(Value::Null, |a| json!(a)));
    if let Value::Object(extra) = data {
        for (k, v) in extra {
            merged.insert(k, v);
        }
    }
    log(
        host,
        kind,
        Some(server),
        Level::Info,
        format!("{prefix}{message}"),
        Some(Value::Object(merged)),
    );
}

/// A route's failure: a refusal Node answers with its own status and code, or a broken step Node answers as a 500 with
/// "<what> failed: <message>".
#[derive(Debug)]
pub enum Failure {
    Refused {
        status: u16,
        message: String,
        code: &'static str,
    },
    Broke(String),
}

impl Failure {
    /// A refusal with a status, a message and a code.
    pub fn refused(status: u16, code: &'static str, message: impl Into<String>) -> Failure {
        Failure::Refused {
            status,
            message: message.into(),
            code,
        }
    }

    /// The answer for this failure, `what` naming the action in the 500 text.
    pub fn respond(self, what: &str) -> Response {
        match self {
            Failure::Refused {
                status,
                message,
                code,
            } => error_response(status, &message, Some(code)),
            Failure::Broke(message) => {
                error_response(500, &format!("{what} failed: {message}"), None)
            }
        }
    }
}

/// A route's answer: the JSON body on success, the failure otherwise.
pub fn answer(result: Result<Value, Failure>, what: &str) -> Response {
    match result {
        Ok(body) => crate::routes::json_response(200, &body),
        Err(failure) => failure.respond(what),
    }
}
