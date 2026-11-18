//! Getting a game server onto disk: the servers.json writer, SteamCMD, build tracking, creation and update flows.
//!
//! This wave holds the core: [`servers_store`] (the single writer of `servers.json`, ADR-013), [`steamcmd`]
//! (provisioning, command lines, the run loop and the verdict) and [`build_tracker`] (installed and remote builds per
//! app id and branch). The creation and update flows build on these.

pub mod auto_update;
pub mod build_tracker;
pub mod creation;
pub mod install_steps;
pub mod plan;
pub mod prereq;
pub mod servers_store;
pub mod steamcmd;
pub mod update;
