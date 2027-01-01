//! Mod sources, the installer and the mod lock: the Rust port of the Node mod-source system (`src/server/services/modSources`,
//! `modService.js`, `modLock.js`, `modRecord.js`, `modUpdates.js`, `data/modTemplates.js`).
//!
//! Every network request goes through gp-net's guarded client (ADR-013 item 5). Every destination in a mods folder is built
//! through `gp_fs::SafePath`, and every zip is opened through `gp_archive`. Providers only read answers; the installer downloads.

#![forbid(unsafe_code)]

pub mod context;
pub mod detect;
pub mod error;
pub mod installer;
pub mod lock;
pub mod modpack;
mod net;
pub mod placement;
pub mod record;
pub mod sources;
pub mod templates;
pub mod updates;
mod util;

pub use context::{Ctx, Endpoints, NetPolicy};
pub use detect::{detect_source, Detected};
pub use error::ModError;
pub use installer::{install_from_source, InstallReport, InstalledMod, Skipped};
pub use lock::{Drift, DriftFile, LockEntry, LockFile, ModLocks};
pub use placement::{install_upload, remove_mod, set_mod_enabled};
pub use record::record_installed;
pub use sources::{
    provider, registry, AssetInfo, BoxFuture, DepRef, FileSpec, Installed, ModSource, Resolved,
    SearchHit, Side,
};
pub use templates::{
    modpack_variables, template, Adapter, DirBase, Framework, ModTemplate, ServerTarget, TEMPLATES,
};
pub use updates::{apply_update, check_updates, CheckError, Status, UpdateOutcome, UpdateRow};
