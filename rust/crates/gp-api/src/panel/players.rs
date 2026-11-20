//! Panel area: players, player admin, lists, stats, network and firewall, ports, rcon rotation, windows. Routes and background work still to be ported from Node (ADR-017).

use std::sync::Arc;

use axum::Router;

use super::PanelHost;

/// The routes of this area.
pub fn routes(_host: Arc<PanelHost>) -> Router {
    Router::new()
}

/// Background work of this area; called once when the panel owner starts.
pub fn start(_host: &Arc<PanelHost>) {}
