//! Panel area: control, config, launch, options, motd, history, batch files, overview, server detail and removal, logs. Routes and background work still to be ported from Node (ADR-017).

use std::sync::Arc;

use axum::Router;

use super::PanelHost;

/// The routes of this area.
pub fn routes(_host: Arc<PanelHost>) -> Router {
    Router::new()
}

/// Background work of this area; called once when the panel owner starts.
pub fn start(_host: &Arc<PanelHost>) {}
