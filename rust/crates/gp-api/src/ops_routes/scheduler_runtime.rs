//! The scheduler at run time (ADR-014): the real executor over the process engine, the content store, the backup service and the
//! update service; the activity events; the 15 s tick; and the offsite timers (retry every 10 min, a check 90 s after start and
//! every 30 min). `OpsHost::spawn_background` starts it.
//!
//! The scheduler's traits are synchronous. The executor blocks on the runtime's handle, and every call into it runs on a blocking
//! thread (the tick's, the routes' runs, or the threads the tick starts), never inside an async task.

use std::future::Future;
use std::sync::{Arc, Weak};
use std::time::Duration;

use gp_backup::create::{CreateRequest, Created};
use gp_backup::ports::ServerGate;
use gp_backup::replication::{ReplicationEvents, ServerDirs};
use gp_backup::types::Kind;
use gp_install::update::UpdateOptions;
use gp_process::lifecycle::broadcast;
use gp_sched::runner::{Clock, Event, EventSink, Executor, Outcome, Scheduler, SystemClock};
use gp_sched::schedule::{system_zone, utf16_prefix, Task, Zone};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::time::{Instant, MissedTickBehavior};

use super::adapters::Events;
use super::host::OpsHost;
use crate::content_routes::creation::services::services;
use crate::routes::truthy;

/// The scheduler the ops runtime runs.
pub type Schedules = Scheduler<SystemClock, HostExecutor>;

/// How often the scheduler decides what is due (Node's `scheduler` timer).
const TICK: Duration = Duration::from_secs(15);
/// How often the offsite retry sweep runs, and the watch for destinations that are behind (Node's `offsite-retry`, `offsite-watch`).
const RETRY: Duration = Duration::from_secs(10 * 60);
const WATCH: Duration = Duration::from_secs(30 * 60);
/// The first watch after start (Node's `setTimeout(checkDestinations, 90_000)`).
const FIRST_WATCH: Duration = Duration::from_secs(90);
/// Node's announcement and command summaries are cut to these many UTF-16 units.
const ANNOUNCE_UNITS: usize = 60;
const REPLY_UNITS: usize = 80;

const GONE: &str = "the panel is shutting down";
const NOT_BACK: &str =
    "The restart ran, but the server did not come back online afterwards. Check its Logs tab.";

/// The scheduler's executor: each call reaches the live panel through the host. The host is held weakly, so the scheduler
/// does not keep it alive.
pub struct HostExecutor {
    host: Weak<OpsHost>,
    handle: Handle,
}

impl HostExecutor {
    /// An executor over a live host, for a scheduler built outside `start` (tests with a fake clock).
    pub fn new(host: &Arc<OpsHost>) -> HostExecutor {
        HostExecutor {
            host: Arc::downgrade(host),
            handle: Handle::current(),
        }
    }

    fn host(&self) -> Option<Arc<OpsHost>> {
        self.host.upgrade()
    }

    fn block<T>(&self, future: impl Future<Output = T>) -> T {
        self.handle.block_on(future)
    }

    /// One broadcast line over RCON, as Node's `broadcast`. `Err` is the reason it was not sent.
    fn say(&self, host: &OpsHost, server: &str, text: &str) -> Result<(), String> {
        let Some(entry) = host.process.engine.servers.get(server) else {
            return Err(format!("{server} is not in servers.json"));
        };
        let engine = host.process.engine.clone();
        let sent = self.block(broadcast(&engine, &entry, text));
        if sent.sent {
            Ok(())
        } else {
            Err(sent.reason.unwrap_or_default())
        }
    }
}

impl Executor for HostExecutor {
    fn server_names(&self) -> Vec<String> {
        self.host()
            .map(|host| host.servers.servers().into_iter().map(|s| s.name).collect())
            .unwrap_or_default()
    }

    fn is_running(&self, server: &str) -> bool {
        let Some(host) = self.host() else {
            return false;
        };
        self.block(host.gate.is_running(server))
    }

    fn has_update(&self, server: &str) -> bool {
        let Some(host) = self.host() else {
            return false;
        };
        self.block(host.content.servers.get(server))
            .is_some_and(|entry| truthy(entry.get("updateAppId")))
    }

    fn warn_players(&self, server: &str, text: &str) {
        let Some(host) = self.host() else {
            return;
        };
        // Node's warnPlayers never throws; a failure is only logged.
        if let Err(reason) = self.say(&host, server, text) {
            tracing::warn!(server, "a warning to the players wasn't sent: {reason}");
        }
    }

    fn backup(&self, server: &str, task: &Task) -> Outcome {
        let Some(host) = self.host() else {
            return Outcome::failed(GONE);
        };
        let reason = if task.name.is_empty() {
            "Scheduled backup".to_string()
        } else {
            task.name.clone()
        };
        let mode = task.options.mode.clone();
        self.block(async move {
            // Waits behind a manual backup of the same server, as Node's runOperation with wait does.
            let _lock = host.locks.acquire(server, "backing up").await;
            let request = CreateRequest {
                kind: Kind::Scheduled,
                reason: Some(reason),
                mode,
                skip_if_unchanged: true,
                on_ready: None,
            };
            match host.create_backup(server, request).await {
                Ok(Created::Made(_)) => Outcome::ok("backed up"),
                Ok(Created::Skipped { .. }) => Outcome::ok("no changes since last backup, skipped"),
                Err(err) => Outcome::failed(err.message),
            }
        })
    }

    fn restart(&self, server: &str) -> Outcome {
        let Some(host) = self.host() else {
            return Outcome::failed(GONE);
        };
        self.block(async move {
            let _lock = host.locks.acquire(server, "restarting").await;
            if let Err(message) = host.gate.stop_and_wait(server).await {
                return Outcome::failed(message);
            }
            match host.gate.start_and_wait(server).await {
                Ok(true) => Outcome::ok("restarted"),
                Ok(false) => Outcome::failed(NOT_BACK),
                Err(message) => Outcome::failed(message),
            }
        })
    }

    fn update(&self, server: &str) -> Outcome {
        let Some(host) = self.host() else {
            return Outcome::failed(GONE);
        };
        self.block(async move {
            // The update service is built on first use; that starts its timers, so it is built inside the runtime.
            let updater = services(&host.content).updater();
            let _lock = host.locks.acquire(server, "updating").await;
            let options = UpdateOptions {
                restart: true,
                ..UpdateOptions::default()
            };
            match updater.update(server, options).await {
                Ok(_) => Outcome::ok("updated"),
                Err(err) => Outcome::failed(err.to_string()),
            }
        })
    }

    fn announce(&self, server: &str, message: &str) -> Outcome {
        let Some(host) = self.host() else {
            return Outcome::failed(GONE);
        };
        match self.say(&host, server, message) {
            Ok(()) => Outcome::ok(format!(
                "announced \"{}\"",
                utf16_prefix(message, ANNOUNCE_UNITS)
            )),
            Err(reason) => Outcome::failed(format!("couldn't announce: {reason}")),
        }
    }

    fn command(&self, server: &str, command: &str) -> Outcome {
        let Some(host) = self.host() else {
            return Outcome::failed(GONE);
        };
        let Some(entry) = host.process.engine.servers.get(server) else {
            return Outcome::failed(format!("{server} is not in servers.json"));
        };
        let engine = host.process.engine.clone();
        match self.block(engine.send_rcon_command(&entry, command)) {
            Ok(reply) => {
                let text = utf16_prefix(reply.trim(), REPLY_UNITS);
                let shown = if text.is_empty() {
                    "no reply"
                } else {
                    text.as_str()
                };
                Outcome::ok(format!("sent ({shown})"))
            }
            Err(err) => Outcome::failed(err.message),
        }
    }
}

/// The scheduler's activity events, through the same log as the rest of the ops work (Node's `logActivity`).
pub struct SchedEvents(pub Arc<Events>);

impl EventSink for SchedEvents {
    fn emit(&self, event: Event) {
        self.0.activity(
            event.event_type,
            event.level,
            event.server.as_deref(),
            &event.message,
            event.data.unwrap_or(Value::Null),
        );
    }
}

/// Builds the scheduler over `state/../schedules.json`, sets the host's slot, and starts the tick and the offsite timers. Called
/// once, by `OpsHost::spawn_background`, inside the runtime.
pub fn start(host: &Arc<OpsHost>) {
    let exec = HostExecutor {
        host: Arc::downgrade(host),
        handle: Handle::current(),
    };
    let zone: Arc<dyn Zone> = Arc::new(system_zone());
    let sink: Arc<dyn EventSink> = Arc::new(SchedEvents(host.events.clone()));
    let path = host.content.dirs.data_dir.join("schedules.json");
    let scheduler: Arc<Schedules> = Arc::new(Scheduler::open(path, SystemClock, zone, exec, sink));
    let _ = host.scheduler.set(scheduler.clone());
    tokio::spawn(tick_loop(scheduler));
    spawn_offsite(host);
}

/// Every 15 s, decides what is due. The first tick is 15 s after start, so nothing runs at start; overdue tasks are skipped.
async fn tick_loop(scheduler: Arc<Schedules>) {
    let mut every = tokio::time::interval_at(Instant::now() + TICK, TICK);
    every.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        let now = SystemClock.now_ms();
        let due = scheduler.clone();
        // The tick starts its runs on threads of their own, so it returns at once.
        let _ = tokio::task::spawn_blocking(move || due.tick(now)).await;
    }
}

fn spawn_offsite(host: &Arc<OpsHost>) {
    let retrying = host.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval_at(Instant::now() + RETRY, RETRY);
        every.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            retrying.replicator.retry_replication().await;
        }
    });

    let watching = host.clone();
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_WATCH).await;
        check_destinations(&watching).await;
        let mut every = tokio::time::interval_at(Instant::now() + WATCH, WATCH);
        every.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            check_destinations(&watching).await;
        }
    });
}

async fn check_destinations(host: &OpsHost) {
    let now = chrono::Utc::now().timestamp_millis();
    host.replicator
        .check_destinations(now, host.config.stale_hours())
        .await;
}

/// The forget hook: a deleted server comes out of every schedule (Node's `forgetServerInSchedules`).
pub fn forget(scheduler: &Schedules, name: &str) {
    if let Err(err) = scheduler.forget_server(name) {
        tracing::warn!(
            server = name,
            "taking a deleted server out of the schedules failed: {err}"
        );
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn the_announcement_summary_is_cut_like_node() {
        let long = "a".repeat(100);
        assert_eq!(utf16_prefix(&long, ANNOUNCE_UNITS).chars().count(), 60);
        assert_eq!(utf16_prefix("short", ANNOUNCE_UNITS), "short");
    }

    #[test]
    fn the_schedule_timers_match_node() {
        assert_eq!(TICK, Duration::from_secs(15));
        assert_eq!(RETRY, Duration::from_secs(600));
        assert_eq!(WATCH, Duration::from_secs(1800));
        assert_eq!(FIRST_WATCH, Duration::from_secs(90));
    }
}
