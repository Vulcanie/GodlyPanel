//! The S5 routes the daemon answers itself when it owns content (ADR-013): files and uploads, creation and update, mods, bundles.

use std::sync::Arc;

use axum::Router;

use crate::content::ContentHost;

pub mod bundles;
pub mod creation;
pub mod files;
pub mod mods;

/// Every content route, ready to merge in front of the proxy.
pub fn routes(host: Arc<ContentHost>) -> Router {
    Router::new()
        .merge(files::routes(host.clone()))
        .merge(creation::routes(host.clone()))
        .merge(mods::routes(host.clone()))
        .merge(bundles::routes(host))
}
