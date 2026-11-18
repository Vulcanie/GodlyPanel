//! Talking to running game servers.
//!
//! * [`rcon`] and [`telnet`]: the consoles the panel sends commands to.
//! * [`a2s`], [`slp`] and [`palworld`]: the status queries the panel polls (what `gamedig` did in the Node app).

pub mod a2s;
pub mod palworld;
pub mod rcon;
pub mod slp;
pub mod telnet;

/// What a status query learned about a server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryState {
    pub name: String,
    pub max_players: u32,
    /// Player names; a game may report a count with blank names, so `player_count` can exceed `players.len()`.
    pub players: Vec<String>,
    pub player_count: u32,
    pub ping_ms: u32,
}
