//! Panel area: the server detail and its labels (ADR-017). Ported from `routes/api.js` (`GET /server/:serverName`, the tags and
//! the session label) and the launch-option rule of `routes/api.js`. Still to port in this area: the control routes, the
//! settings file routes (config, history, launch), the MOTD, the server log and overview, the removal and the batch files.
//!
//! The routes sit behind the administrator role, as Node mounts `api.js`. A server name is looked up before the handler runs,
//! so a missing server answers 404 after the role check, as Node's `router.param` does.

mod audit;
mod cfg;
mod console;
mod control;
mod detail;
pub(crate) mod extra;
mod labels;
mod launch_area;
mod options;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use axum::response::Response;
use axum::routing::{get, post, put};
use axum::Router;
use serde_json::Value;

use super::PanelHost;
use crate::routes::{error_response, require_admin, Caller};

/// What the area's routes share: the panel host and the game types whose start script holds their launch options.
pub struct ServersHost {
    pub panel: Arc<PanelHost>,
    launch_games: HashSet<String>,
    /// One write of `server-options.json` at a time.
    options_lock: tokio::sync::Mutex<()>,
}

impl ServersHost {
    fn new(panel: Arc<PanelHost>) -> ServersHost {
        // The packs are read from GP_GAMES_DIR, or `games` beside the daemon, as the other areas read them.
        let games = std::env::var("GP_GAMES_DIR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map_or_else(|| PathBuf::from("games"), PathBuf::from);
        ServersHost {
            launch_games: detail::launch_option_games(&games),
            options_lock: tokio::sync::Mutex::new(()),
            panel,
        }
    }
}

/// The routes of this area, merged in front of the 404 (the administrator's panel).
pub fn routes(host: Arc<PanelHost>) -> Router {
    let extra = extra::routes(host.clone());
    let panel_host = host.clone();
    let audit_host = host.clone();
    let servers = Arc::new(ServersHost::new(host));
    Router::new()
        .route("/api/server/{serverName}", get(detail::show))
        .route("/api/server/{serverName}/tags", put(labels::set_tags))
        .route("/api/server/{serverName}/session", put(labels::set_session))
        .route("/api/control/{serverName}/{action}", post(control::act))
        .route(
            "/api/control/{serverName}/update/rollback",
            post(control::rollback),
        )
        .route(
            "/api/control/{serverName}/update/status",
            get(control::update_status),
        )
        .route(
            "/api/server/{serverName}/options",
            get(options::show).put(options::set),
        )
        .with_state(servers)
        .merge(extra)
        .merge(cfg::routes(panel_host.clone()))
        .merge(launch_area::routes(panel_host))
        .route_layer(axum::middleware::from_fn_with_state(
            audit_host,
            audit::audit,
        ))
}

/// Background work of this area: none yet. Called once when the panel owner starts.
pub fn start(host: &Arc<PanelHost>) {
    let host = host.clone();
    tokio::spawn(async move { cfg::migrate_shared_configs(&host).await });
}

/// Node's `router.param("serverName")`: the stored server, or a 404 before any permission is looked at.
#[allow(clippy::result_large_err)]
async fn lookup(host: &ServersHost, name: &str) -> Result<Value, Response> {
    host.panel
        .content
        .servers
        .get(name)
        .await
        .ok_or_else(|| error_response(404, "Server not found", None))
}

/// Node's `requireRole("admin")` and then `router.param("serverName")`: the caller first, then the server or a 404.
#[allow(clippy::result_large_err)]
async fn admin_and_server(
    host: &ServersHost,
    caller: &Caller,
    name: &str,
) -> Result<Value, Response> {
    require_admin(caller)?;
    lookup(host, name).await
}

/// Node's `pollServers()` after a label change, sent off without waiting for the cycle (its errors are never shown).
fn poll_soon(host: &ServersHost) {
    let poller = host.panel.process.poller.clone();
    tokio::spawn(async move { poller.poll_all().await });
}
