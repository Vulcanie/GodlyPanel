//! Per-game runtime knowledge for the process engine.
//!
//! * [`Profiles`]: what to send a running game's console and how to read its player list, keyed by the server entry's `type`
//!   (data from `games/runtime/profiles.toml`, see ADR-012 and S4).
//! * [`Launch`]: the recipe a server entry carries for starting its program.

mod launch;
mod profile;

pub use launch::{Launch, LaunchFile};
pub use profile::{Broadcast, PlayersParse, Profile, ProfileError, Profiles, RconDialect};
