//! Panel area: clone, export, import, uploads, creation jobs and the mod pack link (ADR-017). Ported from `routes/api.js`
//! and `routes/mods.js` (the jobs and the pack link) with their services.
//!
//! Done: the mod pack link (`mods/share` GET and PUT, `mods/share/rotate`), in [`shares`]. [`Shares`] is provided to the
//! other areas (the community address reads it to find a token's server). The client manifest, the pack (`mods/client-pack`,
//! built in [`client_pack`]) and `mods/script-id`, in [`packs`]. `GET /api/servers/create/:jobId`, in [`creation`].
//!
//! Clone (`POST .../clone`, `GET /api/clone-jobs/:id`), in [`clone`].
//!
//! Still to port: export (`POST .../export`, `GET /api/export-jobs/:id`
//! and its download), import (`POST /api/import/plan`, `POST /api/import`, `GET /api/import-jobs/:id`), and the modpack
//! upload (`POST /api/uploads/modpack`), in [`modpack`].

pub mod bundle_common;
pub mod bundle_export;
pub mod bundle_import;
pub mod client_pack;
pub mod clone;
pub mod creation;
pub mod modpack;
pub mod packs;
pub mod shares;

use std::sync::Arc;

use axum::Router;

use super::PanelHost;

pub use shares::Shares;

/// The routes of this area.
pub fn routes(host: Arc<PanelHost>) -> Router {
    let bundle = bundle_common::BundleHost::new(host.clone());
    Router::new()
        .merge(shares::routes(host.clone()))
        .merge(packs::routes(host.clone()))
        .merge(modpack::routes(host.clone()))
        .merge(creation::routes(host.clone()))
        .merge(clone::routes(host))
        .merge(bundle_export::routes(bundle.clone()))
        .merge(bundle_import::routes(bundle))
}

/// Background work of this area: none yet. Called once when the panel owner starts.
pub fn start(host: &Arc<PanelHost>) {
    modpack::start(host);
}
