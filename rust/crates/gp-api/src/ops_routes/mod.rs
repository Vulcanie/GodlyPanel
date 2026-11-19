//! The ops routes the daemon answers when it owns ops (`GP_OPS_OWNER=rust`, ADR-014): backups and their offsite copies, the
//! schedules, logs, metrics, storage and diagnostics. The backup routes and the internal loopback routes are here; the rest
//! join through their own modules.

pub mod adapters;
pub mod backups;
pub mod config;
pub mod destinations;
pub mod diagnostics;
pub mod host;
pub mod internal;
pub mod logs;
pub mod metrics;
pub mod ops_runtime;
pub mod scheduler_runtime;
pub mod schedules;
pub mod storage;

use std::sync::Arc;

use axum::Router;

pub use host::{OpsHost, ServerForget};

/// Every public ops route, ready to merge in front of the proxy.
pub fn routes(host: Arc<OpsHost>) -> Router {
    Router::new()
        .merge(backups::routes(host.clone()))
        .merge(destinations::routes(host.clone()))
        .merge(schedules::routes(host.clone()))
        .merge(logs::routes(host.clone()))
        .merge(metrics::routes(host.clone()))
        .merge(storage::routes(host.clone()))
        .merge(diagnostics::routes(host))
}
