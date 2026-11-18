//! Restarts a server that dies while it is meant to be running, for servers that have asked for it (`autoRestart`), and starts
//! the servers set to start with the panel (port of `services/crashWatcher.js`).
//!
//! Runs every few seconds off the poller's view of who is online. The decisions are in `crash.rs`; this applies them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::task::JoinHandle;

use crate::activity::{Activity, ActivityEvent, Level};
use crate::control::Engine;
use crate::crash::{self, Action, Reason};
use crate::entry::ServerEntry;
use crate::intent::Desired;
use crate::lifecycle::{self, Waits};
use crate::options::OptionsStore;
use crate::poll::Poller;
use crate::settings::SettingsStore;
use crate::state;

struct Watch {
    policy: crash::State,
    intent_at: Option<u64>,
    restarted_by_watcher: bool,
}

/// What the watcher currently thinks of a server, for the panel's display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryState {
    pub gave_up: bool,
    pub restarts_in_window: usize,
    pub unresponsive: bool,
    /// The watcher has watched it come online, so from now on its going down counts as a crash.
    pub seen_up: bool,
}

pub struct Supervisor {
    engine: Arc<Engine>,
    poller: Arc<Poller>,
    options: OptionsStore,
    settings: SettingsStore,
    activity: Activity,
    pub waits: Waits,
    panel_started: u64,
    states: Mutex<HashMap<String, Watch>>,
}

fn event(kind: &str, server: &str, level: Level, message: String) -> ActivityEvent {
    ActivityEvent {
        kind: kind.to_string(),
        server: Some(server.to_string()),
        level,
        message,
        data: None,
    }
}

impl Supervisor {
    pub fn new(
        engine: Arc<Engine>,
        poller: Arc<Poller>,
        options: OptionsStore,
        settings: SettingsStore,
        activity: Activity,
    ) -> Supervisor {
        Supervisor {
            engine,
            poller,
            options,
            settings,
            activity,
            waits: Waits::default(),
            panel_started: crate::now_ms(),
            states: Mutex::new(HashMap::new()),
        }
    }

    fn states(&self) -> std::sync::MutexGuard<'_, HashMap<String, Watch>> {
        self.states.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn config(&self, hang_restart_ms: Option<u64>) -> crash::Config {
        let r = self.settings.recovery();
        crash::Config {
            grace_ms: u64::from(r.grace_sec) * 1000,
            max_restarts: r.max_restarts as usize,
            window_ms: u64::from(r.window_min) * 60_000,
            startup_grace_ms: u64::from(r.startup_grace_min) * 60_000,
            hang_restart_ms,
        }
    }

    /// What the watcher currently thinks of a server.
    pub fn recovery_state(&self, name: &str) -> RecoveryState {
        match self.states().get(name) {
            Some(w) => RecoveryState {
                gave_up: w.policy.gave_up,
                restarts_in_window: w.policy.restarts.len(),
                unresponsive: w.policy.unresponsive,
                seen_up: w.policy.up,
            },
            None => RecoveryState {
                gave_up: false,
                restarts_in_window: 0,
                unresponsive: false,
                seen_up: false,
            },
        }
    }

    /// Forget a server's history, so a manual start gives it a fresh set of tries.
    pub fn reset_recovery(&self, name: &str) {
        self.states().remove(name);
    }

    /// One look at every server.
    pub async fn check_once(self: &Arc<Self>, now: u64) {
        let servers = self.engine.servers.all();
        for server in servers.iter() {
            let options = self.options.get(&server.name);
            if !options.auto_restart {
                self.states().remove(&server.name);
                continue;
            }

            let at = self.engine.intent.since(&server.name);
            {
                let mut states = self.states();
                let stale = states.get(&server.name).is_none_or(|w| w.intent_at != at);
                // Someone started or stopped it by hand since we last looked: a clean slate. A server started during this
                // session is expected to come up; one that was already meant to be running before the panel started (and may
                // have been down since the PC was off) is not judged until it has been seen online.
                if stale {
                    let mut policy = crash::State::default();
                    if at.is_some_and(|t| t >= self.panel_started) {
                        policy.pending_since = at;
                    }
                    states.insert(
                        server.name.clone(),
                        Watch {
                            policy,
                            intent_at: at,
                            restarted_by_watcher: false,
                        },
                    );
                }
            }
            if self.engine.intent.get(&server.name) != Some(Desired::Running) {
                continue;
            }

            // Mid-backup, mid-update, mid-restart: the server being down is expected. When it ends, the server gets the same
            // time to load as a restart would before it is judged.
            if self.engine.ops.current(&server.name).is_some() {
                if let Some(w) = self.states().get_mut(&server.name) {
                    w.policy.down_since = None;
                    w.policy.pending_since = Some(now);
                    w.policy.unresponsive = false;
                }
                continue;
            }

            let online = self.poller.status(&server.name).is_some_and(|s| s.online);
            // (Asked every few seconds about every server that is down, so from the shared listing, not a lookup each.)
            let alive = if online {
                Some(true)
            } else {
                state::is_program_alive(&self.engine, server, true).await
            };
            let hang_ms = options
                .restart_when_unresponsive
                .then(|| options.unresponsive_minutes * 60_000);
            let cfg = self.config(hang_ms);

            let policy = match self.states().get(&server.name) {
                Some(w) => w.policy.clone(),
                None => continue,
            };
            let decision = crash::step(&policy, crash::Seen { online, alive, now }, &cfg);
            if decision.action == Some(Action::Restart)
                && self.engine.ops.current(&server.name).is_some()
            {
                continue;
            }
            let restarted_by_watcher = {
                let mut states = self.states();
                let Some(w) = states.get_mut(&server.name) else {
                    continue;
                };
                w.policy = decision.state;
                if decision.action == Some(Action::Restart) {
                    w.restarted_by_watcher = true;
                }
                let was = w.restarted_by_watcher;
                if decision.action == Some(Action::Recovered) {
                    w.restarted_by_watcher = false;
                }
                was
            };

            let name = &server.name;
            match decision.action {
                // Only worth saying when the panel itself brought it back.
                Some(Action::Recovered) if restarted_by_watcher => self.activity.log(event(
                    "server.recovered",
                    name,
                    Level::Info,
                    format!("{name} is back online."),
                )),
                Some(Action::Unresponsive) => self.activity.log(event(
                    "server.unresponsive",
                    name,
                    Level::Warn,
                    format!("{name} is still running but has stopped answering. It was left alone in case it is saving; stop it from the panel if it doesn't come back."),
                )),
                Some(Action::GiveUp) => {
                    let r = self.settings.recovery();
                    self.activity.log(event(
                        "server.gave_up",
                        name,
                        Level::Error,
                        format!("{name} keeps going down ({} automatic restarts in {} minutes), so the panel has stopped restarting it. Check its log, then start it yourself.", r.max_restarts, r.window_min),
                    ));
                }
                Some(Action::Restart) => {
                    let me = Arc::clone(self);
                    let server = server.clone();
                    let reason = decision.reason.unwrap_or(Reason::Crashed);
                    let minutes = options.unresponsive_minutes;
                    tokio::spawn(async move { me.restart(&server, reason, minutes).await });
                }
                _ => {}
            }
        }
    }

    async fn restart(&self, server: &ServerEntry, reason: Reason, unresponsive_minutes: u64) {
        let name = &server.name;
        let hung = reason == Reason::Hung;
        self.activity.log(event(
            if hung { "server.hung" } else { "server.crashed" },
            name,
            Level::Warn,
            if hung {
                format!("{name} was running but hadn't answered for {unresponsive_minutes} minutes, so it is being restarted.")
            } else if reason == Reason::StartTimeout {
                format!("{name} didn't come back after its restart.")
            } else {
                format!("{name} went down unexpectedly.")
            },
        ));
        let result: Result<(), String> = async {
            let _guard = self
                .engine
                .ops
                .try_acquire(name, "restarting")
                .map_err(|e| e.to_string())?;
            // A hung program is still there: stop it (the normal stop, which falls back to ending the process when it doesn't
            // answer) before starting it again.
            if hung {
                lifecycle::stop_and_wait(&self.engine, &self.poller, server, &self.waits)
                    .await
                    .map_err(|e| e.message)?;
            }
            self.engine.start(server).await.map_err(|e| e.message)?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => self.activity.log(event(
                "server.restarted.auto",
                name,
                Level::Info,
                format!("{name} was restarted automatically."),
            )),
            Err(e) => self.activity.log(event(
                "server.restart_failed",
                name,
                Level::Error,
                format!("{name} couldn't be restarted: {e}"),
            )),
        }
    }

    /// Start the servers set to start with the panel, spaced out so they don't all load at once. Skips any already running
    /// (the panel restarting doesn't stop games).
    pub async fn start_auto_start_servers(&self) {
        let delay = Duration::from_secs(u64::from(self.settings.startup().auto_start_delay_sec));
        let mut first = true;
        let servers = self.engine.servers.all();
        for server in servers.iter() {
            if !self.options.get(&server.name).auto_start {
                continue;
            }
            if self.poller.status(&server.name).is_some_and(|s| s.online)
                || self.engine.pids.live_pid(&server.name).is_some()
            {
                continue;
            }
            if !first {
                tokio::time::sleep(delay).await;
            }
            first = false;
            let guard = self.engine.ops.acquire(&server.name, "starting").await;
            let result = self.engine.start(server).await;
            drop(guard);
            let name = &server.name;
            match result {
                Ok(_) => self.activity.log(event(
                    "server.autostarted",
                    name,
                    Level::Info,
                    format!("{name} was started with the panel."),
                )),
                Err(e) => self.activity.log(event(
                    "server.start_failed",
                    name,
                    Level::Error,
                    format!("{name} couldn't be started with the panel: {}", e.message),
                )),
            }
        }
    }

    /// Look at every server every `interval` (Node: every few seconds).
    pub fn spawn_loop(self: Arc<Self>, interval: Duration) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                self.check_once(crate::now_ms()).await;
            }
        })
    }
}
