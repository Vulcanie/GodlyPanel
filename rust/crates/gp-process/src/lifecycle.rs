//! Stop, start and say-something that wait for the result (port of `services/serverLifecycle.js`).
//!
//! The control routes return the moment a command has been sent; backups, scheduled restarts and crash recovery need to know
//! the server has really gone (or really come up) before the next step.

use std::time::Duration;

use crate::control::{Engine, ProcError};
use crate::entry::ServerEntry;
use crate::poll::Poller;
use crate::state;

/// How long each wait may take, and how often it looks. The defaults are the Node ones; tests shorten them.
#[derive(Debug, Clone)]
pub struct Waits {
    pub stop_timeout: Duration,
    pub start_timeout: Duration,
    pub every: Duration,
    /// A program that has been gone for this long after starting isn't loading, it died.
    pub dead_after: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Waits {
            stop_timeout: Duration::from_secs(180),
            start_timeout: Duration::from_secs(300),
            every: Duration::from_secs(2),
            dead_after: Duration::from_secs(20),
        }
    }
}

/// True once the server has really finished stopping, false after `timeout`.
pub async fn wait_until_stopped(
    engine: &Engine,
    entry: &ServerEntry,
    timeout: Duration,
    every: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if state::is_fully_stopped(engine, entry).await {
            return true;
        }
        tokio::time::sleep(every).await;
    }
    state::is_fully_stopped(engine, entry).await
}

/// True once the server answers a poll. False if it never does, if `cancelled` says to stop waiting, or if its program has
/// plainly died (not seen twice in a row, past `dead_after`), so nothing waits minutes on a server that is already gone.
pub async fn wait_until_online(
    engine: &Engine,
    poller: &Poller,
    entry: &ServerEntry,
    waits: &Waits,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> bool {
    let started = tokio::time::Instant::now();
    let deadline = started + waits.start_timeout;
    let mut gone_in_a_row = 0;
    while tokio::time::Instant::now() < deadline && !cancelled() {
        if poller.poll_now(&entry.name).await.is_some_and(|s| s.online) {
            return true;
        }
        gone_in_a_row = if state::is_program_alive(engine, entry, false).await == Some(false) {
            gone_in_a_row + 1
        } else {
            0
        };
        if gone_in_a_row >= 2 && started.elapsed() >= waits.dead_after {
            return false;
        }
        tokio::time::sleep(waits.every).await;
    }
    false
}

/// Stop the server and wait until it has finished. Returns whether it had been running; an error if it is still up after the
/// timeout.
pub async fn stop_and_wait(
    engine: &Engine,
    poller: &Poller,
    entry: &ServerEntry,
    waits: &Waits,
) -> Result<bool, ProcError> {
    let seen_online = poller.status(&entry.name).is_some_and(|s| s.online);
    if !state::is_server_running(engine, entry, seen_online).await {
        return Ok(false);
    }
    engine.stop(entry).await?;
    if !wait_until_stopped(engine, entry, waits.stop_timeout, waits.every).await {
        return Err(ProcError::new(format!(
            "{} was asked to stop but is still running after {}s.",
            entry.name,
            waits.stop_timeout.as_secs()
        )));
    }
    Ok(true)
}

/// Start the server and wait for it to answer. `false` means it never did within the timeout.
pub async fn start_and_wait(
    engine: &Engine,
    poller: &Poller,
    entry: &ServerEntry,
    waits: &Waits,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Result<bool, ProcError> {
    engine.start(entry).await?;
    Ok(wait_until_online(engine, poller, entry, waits, cancelled).await)
}

/// Why a message could not be sent to the game's chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broadcast {
    pub sent: bool,
    pub reason: Option<String>,
}

/// Say something in the game's chat. `reason` says why not when it couldn't be sent (no broadcast command for this game, no
/// RCON set up, the server didn't answer).
pub async fn broadcast(engine: &Engine, entry: &ServerEntry, message: &str) -> Broadcast {
    let not_sent = |reason: &str| Broadcast {
        sent: false,
        reason: Some(reason.to_string()),
    };
    let profile = engine.profiles.for_type(&entry.kind);
    let Some(template) = &profile.broadcast else {
        return not_sent("there is no known way to broadcast a message in this game");
    };
    if entry.rcon_port.is_none() || entry.rcon_password.as_deref().unwrap_or("").is_empty() {
        return not_sent("RCON isn't set up for this server");
    }
    let command = template.render(message);
    match engine.send_rcon_command(entry, &command).await {
        Ok(_) => Broadcast {
            sent: true,
            reason: None,
        },
        // Some commands never get an answer; the timeout then only means nothing came back.
        Err(e)
            if profile.answers_nothing(&command)
                && e.message.to_lowercase().contains("timeout") =>
        {
            Broadcast {
                sent: true,
                reason: None,
            }
        }
        Err(e) => not_sent(&e.message),
    }
}

/// Tell players in-game, where the game has a broadcast command. Never fails.
pub async fn warn_players(engine: &Engine, entry: &ServerEntry, message: &str) -> bool {
    let result = broadcast(engine, entry, message).await;
    if let Some(reason) = &result.reason {
        if !reason.contains("no known way") && !reason.contains("isn't set up") {
            tracing::warn!("Warning to {} failed: {reason}", entry.name);
        }
    }
    result.sent
}
