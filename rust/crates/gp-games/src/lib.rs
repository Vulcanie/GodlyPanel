//! Per-game runtime knowledge for the process engine.
//!
//! * [`Profiles`]: what to send a running game's console and how to read its player list, keyed by the server entry's `type`
//!   (data from `games/runtime/profiles.toml`, see ADR-012 and S4).
//! * [`Launch`]: the recipe a server entry carries for starting its program.
//! * Game packs (`games/*.toml`, schema v1): [`load_all_packs`] loads and validates them, [`validate_pack`] lists what is
//!   wrong with one, and [`resolve_values`] and the `build_*` functions render it for a server, with the same results as
//!   the Node implementation (`src/server/games/packs.js`, `packRuntime.js`).

mod backtrack;
mod js;
mod launch;
mod load;
mod pack;
mod pattern;
mod profile;
mod render;
mod validate;

pub use js::{Params, Val, Values};
pub use launch::{Launch, LaunchFile};
pub use load::{load_all_packs, LoadError, Pack};
pub use pack::{parse_pack, PackError};
mod script;
pub use profile::{Broadcast, PlayersParse, Profile, ProfileError, Profiles, RconDialect};
pub use render::{
    build_config_files, build_entry_fields, build_install_steps, build_launch, build_stop,
    build_warnings, fill, for_os, quote_arg, quote_argv, resolve_values, resolve_values_with,
    supports_os, EntryFields, OsRandom, PackConfigFile, PackInstallStep, PackLaunch, PackStop,
    RandomSource, RenderError,
};
pub use script::{script_args, start_script};
pub use validate::{validate_pack, BUILTINS, SCHEMA_VERSION, WEB_RESOLVERS};
