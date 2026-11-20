//! The panel owner (ADR-017, `GP_PANEL_OWNER=rust`): the routes and background work that were still Node's after S3 to S7, built
//! over the other owners. With it the daemon answers every route in the contract and needs no Node app: an unknown `/api` path is a 404.
//!
//! One module per area. Each has `routes(host) -> Router` and `start(&host)` (background work, called once). Areas keep their own
//! state inside their module; what another area needs goes through [`PanelHost::provide`] and [`PanelHost::get`].

pub mod accounts;
pub mod community;
pub mod jobs;
pub mod look;
pub mod players;
pub mod servers;
pub mod settings;
pub mod status;
pub mod updates;

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;

use crate::content::ContentHost;
use crate::host::ProcessHost;
use crate::integrations::IntegrationsHost;
use crate::ops_routes::OpsHost;
use crate::state::AppState;

/// What every area shares.
pub struct PanelHost {
    pub state: Arc<AppState>,
    pub content: Arc<ContentHost>,
    pub process: Arc<ProcessHost>,
    pub ops: Arc<OpsHost>,
    pub integrations: Arc<IntegrationsHost>,
    shared: Mutex<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

impl PanelHost {
    pub fn new(
        state: Arc<AppState>,
        content: Arc<ContentHost>,
        process: Arc<ProcessHost>,
        ops: Arc<OpsHost>,
        integrations: Arc<IntegrationsHost>,
    ) -> Arc<PanelHost> {
        Arc::new(PanelHost {
            state,
            content,
            process,
            ops,
            integrations,
            shared: Mutex::new(HashMap::new()),
        })
    }

    /// Makes a value of type `T` available to the other areas (one per type; a second call replaces the first).
    pub fn provide<T: Any + Send + Sync>(&self, value: Arc<T>) {
        if let Ok(mut map) = self.shared.lock() {
            map.insert(TypeId::of::<T>(), value);
        }
    }

    /// The value another area provided for `T`, if it has.
    pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        let map = self.shared.lock().ok()?;
        let value = map.get(&TypeId::of::<T>())?.clone();
        value.downcast::<T>().ok()
    }

    /// Starts every area's background work. Call once, before serving.
    pub fn start(self: &Arc<Self>) {
        accounts::start(self);
        settings::start(self);
        look::start(self);
        status::start(self);
        servers::start(self);
        players::start(self);
        jobs::start(self);
        community::start(self);
        updates::start(self);
    }
}

/// Every panel route, to merge in front of the 404.
pub fn routes(host: &Arc<PanelHost>) -> Router {
    Router::new()
        .merge(accounts::routes(host.clone()))
        .merge(settings::routes(host.clone()))
        .merge(look::routes(host.clone()))
        .merge(status::routes(host.clone()))
        .merge(servers::routes(host.clone()))
        .merge(players::routes(host.clone()))
        .merge(jobs::routes(host.clone()))
        .merge(community::routes(host.clone()))
        .merge(updates::routes(host.clone()))
}
