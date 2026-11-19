//! Filled in by a later wave of the ops routes (see `mod.rs`). Nothing is routed here yet.

use std::sync::Arc;

use axum::Router;

use super::host::OpsHost;

pub fn routes(host: Arc<OpsHost>) -> Router {
    let _ = host;
    Router::new()
}
