//! Panel area: appearance, art, templates and presets (ADR-017). Ported from `routes/appearance.js`, `routes/art.js`, the preset
//! and template routes of `routes/api.js`, `services/{artService,presetService}.js`, `data/appearanceStore.js` and the template
//! parts of `services/serverCreationService.js`.
//!
//! Nothing here runs on a timer: Node loads its stores at start-up, and this area reads its files per request, under one lock
//! for each kind of write. [`public_routes`] is the part the community address shares (the list and the art).

mod appearance;
mod art;
mod image;
mod presets;
pub(crate) mod templates;
mod util;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use gp_process::activity::Activity;

use super::PanelHost;
use crate::ops_routes::adapters::activity_listener;

/// What the area's routes share: the panel host, the template catalogue, the activity log, the artwork cache and the two write
/// locks (appearance, presets).
pub struct LookHost {
    pub panel: Arc<PanelHost>,
    pub catalog: Arc<templates::Catalog>,
    pub activity: Activity,
    pub art: art::ArtCache,
    appearance_lock: tokio::sync::Mutex<()>,
    presets_lock: tokio::sync::Mutex<()>,
}

impl LookHost {
    fn new(panel: Arc<PanelHost>) -> LookHost {
        // The packs are read from GP_GAMES_DIR, or `games` beside the daemon, as the creation routes read them.
        let games = std::env::var("GP_GAMES_DIR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map_or_else(|| PathBuf::from("games"), PathBuf::from);
        let catalog = Arc::new(templates::Catalog::load(&games));
        let log = panel
            .state
            .dirs
            .data_dir
            .join("state")
            .join("activity.jsonl");
        let activity = Activity::new(log, Some(activity_listener(panel.process.clone())));
        LookHost {
            panel,
            catalog,
            activity,
            art: art::ArtCache::new(),
            appearance_lock: tokio::sync::Mutex::new(()),
            presets_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// `appearance.json`, in the data folder.
    fn appearance_path(&self) -> PathBuf {
        self.panel.state.dirs.data_dir.join("appearance.json")
    }

    /// The folder an uploaded banner is kept in.
    fn custom_art_dir(&self) -> PathBuf {
        self.panel.state.dirs.data_dir.join("art")
    }

    /// The folder the artwork found on Steam is cached in.
    fn art_cache_dir(&self) -> PathBuf {
        self.panel.state.dirs.data_dir.join("cache").join("art")
    }
}

/// The routes of this area, merged in front of the 404 (the administrator's panel).
pub fn routes(host: Arc<PanelHost>) -> Router {
    let look = Arc::new(LookHost::new(host));
    Router::new()
        .merge(appearance::routes(look.clone()))
        .merge(art::routes(look.clone()))
        .merge(templates::routes(look.clone()))
        .merge(presets::routes(look))
}

/// The part of this area the community address shares: the appearance list and the artwork. Each caller applies its own
/// sign-in rules around them.
pub fn public_routes(host: Arc<PanelHost>) -> Router {
    let look = Arc::new(LookHost::new(host));
    Router::new()
        .merge(appearance::public_routes(look.clone()))
        .merge(art::routes(look))
}

/// Background work of this area: none, since Node's area has no timers. Called once when the panel owner starts.
pub fn start(_host: &Arc<PanelHost>) {}
