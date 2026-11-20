//! The second half of the servers area (ADR-017): a server's log, its message of the day, its overview and checklist, what
//! removing it would delete (and the removal), and the launch script editor. Ported from Node's `routes/serverWindowRoutes.js`
//! (log), `routes/api.js` (MOTD, removal), `routes/operations.js` (overview, checklist) and `routes/batchFiles.js`.

mod access;
mod batch;
mod checklist;
mod log_view;
mod motd;
mod overview;
pub(crate) mod removal;

use std::sync::Arc;

use axum::routing::{delete, get};
use axum::Router;

use crate::panel::PanelHost;

/// The routes of this part, merged into the servers area.
pub fn routes(host: Arc<PanelHost>) -> Router {
    Router::new()
        .route("/api/server/{serverName}/log", get(log_view::show))
        .route(
            "/api/server/{serverName}/motd",
            get(motd::show).put(motd::update),
        )
        .route("/api/server/{serverName}/overview", get(overview::show))
        .route("/api/server/{serverName}/checklist", get(checklist::show))
        .route("/api/server/{serverName}/removal", get(removal::show))
        .route("/api/server/{serverName}", delete(removal::delete))
        .route(
            "/api/batch-files/by-server/{serverName}",
            get(batch::read).post(batch::write),
        )
        .with_state(host)
}
