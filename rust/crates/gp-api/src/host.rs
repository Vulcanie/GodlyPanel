//! The process engine inside the daemon (ADR-012): the engine, the poller, the crash watcher, the job locks and the live-update
//! hub, wired together.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use gp_games::Profiles;
use gp_process::activity::{Activity, ActivityEvent};
use gp_process::adopt;
use gp_process::control::Engine;
use gp_process::intent::Desired;
use gp_process::ops::{OpEvent, OpGuard, Ops};
use gp_process::options::OptionsStore;
use gp_process::poll::{Poller, StatusChange};
use gp_process::settings::SettingsStore;
use gp_process::supervisor::Supervisor;
use serde_json::{json, Map, Value};

use crate::hub::{frame, Audience, Hub};
use crate::state::{AppState, StreamCutter};

/// A job lock held for Node. Node renews it while its job runs; one that is not renewed (Node died mid-job) is let go, so a
/// crash can never leave a server locked.
const LEASE: Duration = Duration::from_secs(60);
/// Activity events kept for Node to collect.
const FEED_KEEP: usize = 500;
/// How often the crash watcher looks (Node: every 5 seconds).
const WATCH_EVERY: Duration = Duration::from_secs(5);
/// Servers set to start with the panel are started this long after it boots (Node: 12 seconds).
const AUTOSTART_AFTER: Duration = Duration::from_secs(12);

struct Lease {
    // Held for its Drop: letting go of it frees the server's lock.
    guard: OpGuard,
    name: String,
    expires: Instant,
}

/// Locks held on behalf of the Node app, by token.
#[derive(Default)]
pub struct Leases {
    next: AtomicU64,
    map: Mutex<HashMap<String, Lease>>,
}

impl Leases {
    fn map(&self) -> MutexGuard<'_, HashMap<String, Lease>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keep `guard` for Node; the token names it.
    pub fn add(&self, name: &str, guard: OpGuard) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let token = format!("{nanos:x}-{:x}", self.next.fetch_add(1, Ordering::Relaxed));
        self.map().insert(
            token.clone(),
            Lease {
                guard,
                name: name.to_string(),
                expires: Instant::now() + LEASE,
            },
        );
        token
    }

    /// Push the expiry out. False when the lease is gone (it expired, or was released).
    pub fn renew(&self, token: &str) -> bool {
        match self.map().get_mut(token) {
            Some(l) => {
                l.expires = Instant::now() + LEASE;
                true
            }
            None => false,
        }
    }

    /// Let the lock go. False when there was no such lease.
    pub fn release(&self, token: &str) -> bool {
        self.map().remove(token).is_some()
    }

    /// Change what the held job is called.
    pub fn relabel(&self, token: &str, op: &str) -> bool {
        match self.map().get(token) {
            Some(l) => {
                l.guard.set_label(op);
                true
            }
            None => false,
        }
    }

    /// Whether the job holding this lease has been asked to stop waiting.
    pub fn cancelled(&self, token: &str) -> Option<bool> {
        self.map().get(token).map(|l| l.guard.is_cancelled())
    }

    /// Let go of every lease that was not renewed. Returns the servers freed.
    pub fn sweep(&self) -> Vec<String> {
        let now = Instant::now();
        let mut map = self.map();
        let expired: Vec<String> = map
            .iter()
            .filter(|(_, l)| l.expires <= now)
            .map(|(t, _)| t.clone())
            .collect();
        expired
            .into_iter()
            .filter_map(|t| map.remove(&t).map(|l| l.name))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.map().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Activity events the Rust side wrote, numbered, for the Node app's own listeners (the notifier, Discord). The integrations
/// (ADR-015) listen to the same events live through `subscribe`.
pub struct Feed {
    inner: Mutex<(u64, VecDeque<(u64, Value)>)>,
    live: tokio::sync::broadcast::Sender<Value>,
}

impl Default for Feed {
    fn default() -> Self {
        Feed {
            inner: Mutex::default(),
            live: tokio::sync::broadcast::channel(256).0,
        }
    }
}

impl Feed {
    /// Every event pushed from now on, as it is written. A slow listener loses the oldest (the channel is bounded).
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<Value> {
        self.live.subscribe()
    }

    fn inner(&self) -> MutexGuard<'_, (u64, VecDeque<(u64, Value)>)> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn push(&self, event: Value) {
        let mut g = self.inner();
        g.0 += 1;
        let n = g.0;
        g.1.push_back((n, event.clone()));
        while g.1.len() > FEED_KEEP {
            g.1.pop_front();
        }
        drop(g);
        // No listener is a normal state (the integrations are off).
        let _ = self.live.send(event);
    }

    /// The events numbered after `after`, each with its number, and the latest number.
    pub fn after(&self, after: u64) -> (Vec<Value>, u64) {
        let g = self.inner();
        let events =
            g.1.iter()
                .filter(|(n, _)| *n > after)
                .map(|(n, e)| json!({ "seq": n, "event": e }))
                .collect();
        (events, g.0)
    }
}

/// What a viewer who is not an administrator is shown of a server's status: enough to see what is running and how to join,
/// nothing that amounts to a credential (port of `sanitizeServerStatus`).
const GUEST_FIELDS: [&str; 11] = [
    "type",
    "online",
    "playerCount",
    "playerList",
    "maxplayers",
    "ping",
    "sessionName",
    "joinAddress",
    "session",
    "port",
    "tags",
];

pub fn sanitize_for_guest(status: &Value) -> Value {
    let mut out = Map::new();
    if let Some(obj) = status.as_object() {
        for field in GUEST_FIELDS {
            if let Some(v) = obj.get(field) {
                out.insert(field.to_string(), v.clone());
            }
        }
    }
    Value::Object(out)
}

pub struct ProcessHost {
    pub state: Arc<AppState>,
    pub engine: Arc<Engine>,
    pub poller: Arc<Poller>,
    pub supervisor: Arc<Supervisor>,
    pub hub: Arc<Hub>,
    pub leases: Leases,
    pub feed: Arc<Feed>,
    /// Lock table of the ops host (backups, restores); merged into the snapshot so Node sees those jobs.
    pub extra_ops: Arc<OnceLock<Ops>>,
    settings: SettingsStore,
}

fn activity_json(e: &ActivityEvent) -> Value {
    let mut v = json!({
        "t": gp_auth::users::iso_from_millis(crate::identity::now_ms()),
        "type": e.kind,
        "server": e.server,
        "level": e.level,
        "message": e.message,
    });
    if let (Some(data), Some(obj)) = (&e.data, v.as_object_mut()) {
        if !data.is_null() {
            obj.insert("data".into(), data.clone());
        }
    }
    v
}

impl ProcessHost {
    /// Build the engine and everything around it over the daemon's data folder. Nothing runs until [`ProcessHost::spawn_background`].
    pub fn new(state: Arc<AppState>, profiles: Arc<Profiles>) -> Arc<ProcessHost> {
        let hub = Arc::new(Hub::new());
        let feed = Arc::new(Feed::default());
        let data = state.dirs.data_dir.clone();

        let extra_ops: Arc<OnceLock<Ops>> = Arc::new(OnceLock::new());
        let ops = {
            let (hub, extra) = (hub.clone(), extra_ops.clone());
            Ops::new(Some(Arc::new(move |e: OpEvent| {
                // A stop or a start made during a backup ends while the backup still holds the server.
                let operation = e
                    .operation
                    .or_else(|| extra.get().and_then(|ops| ops.current(&e.server_name)));
                hub.broadcast_all(&json!({
                    "type": "server_operation",
                    "serverName": e.server_name,
                    "operation": operation,
                }));
            })))
        };
        let mut engine = Engine::new(&state.dirs, profiles, ops);
        let window_mode = SettingsStore::new(state.dirs.config_path());
        engine.default_window_mode = Arc::new(move || window_mode.default_window_mode());
        let engine = Arc::new(engine);

        let activity = {
            let (hub, feed, state) = (hub.clone(), feed.clone(), state.clone());
            Activity::new(
                data.join("state").join("activity.jsonl"),
                Some(Arc::new(move |e: &ActivityEvent| {
                    let event = activity_json(e);
                    feed.push(event.clone());
                    hub.broadcast(
                        &json!({ "type": "activity", "event": event }),
                        &Audience::Permission {
                            permission: "activity.view".into(),
                            server: e.server.clone(),
                        },
                        &state.roles(),
                    );
                })),
            )
        };

        let poller = Arc::new(Poller::new(engine.clone()));
        let supervisor = Arc::new(Supervisor::new(
            engine.clone(),
            poller.clone(),
            OptionsStore::new(data.join("state").join("server-options.json")),
            SettingsStore::new(state.dirs.config_path()),
            activity,
        ));
        let host = Arc::new(ProcessHost {
            settings: SettingsStore::new(state.dirs.config_path()),
            state,
            engine,
            poller,
            supervisor,
            hub,
            leases: Leases::default(),
            feed,
            extra_ops,
        });
        let cut = host.hub.clone();
        let _ = host
            .state
            .stream_cutter
            .set(StreamCutter(Box::new(move |sids| {
                cut.drop_where(|v| v.sid.as_ref().is_some_and(|s| sids.contains(s)));
            })));
        host
    }

    /// Tell every stream that a server's status changed: the full status to administrators, the guest view to everyone else.
    pub fn publish_status(&self, change: &StatusChange) {
        let full = serde_json::to_value(&change.status).unwrap_or(Value::Null);
        let event = |status: Value| {
            frame(&json!({ "type": "server_update", "serverName": change.name, "status": status }))
        };
        let admin = event(full.clone());
        let guest = event(sanitize_for_guest(&full));
        self.hub.send_where(|v| {
            Some(if v.role.as_deref() == Some("admin") {
                admin.clone()
            } else {
                guest.clone()
            })
        });
    }

    /// Everything Node's mirror needs in one read: statuses, running jobs, recovery state and each server's intent.
    pub fn snapshot(&self) -> Value {
        let statuses: Map<String, Value> = self
            .poller
            .all()
            .into_iter()
            .map(|(n, s)| (n, serde_json::to_value(s).unwrap_or(Value::Null)))
            .collect();
        let mut ops: Map<String, Value> = self
            .engine
            .ops
            .all()
            .into_iter()
            .map(|(name, op, since)| {
                let cancelled = self.engine.ops.is_cancelled(&name);
                (
                    name,
                    json!({ "op": op, "since": since, "cancelled": cancelled }),
                )
            })
            .collect();
        if let Some(extra) = self.extra_ops.get() {
            for (name, op, since) in extra.all() {
                let cancelled = extra.is_cancelled(&name);
                ops.entry(name)
                    .or_insert_with(|| json!({ "op": op, "since": since, "cancelled": cancelled }));
            }
        }
        let mut recovery = Map::new();
        let mut intent = Map::new();
        for server in self.engine.servers.all().iter() {
            let r = self.supervisor.recovery_state(&server.name);
            recovery.insert(
                server.name.clone(),
                serde_json::to_value(r).unwrap_or(Value::Null),
            );
            if let Some(d) = self.engine.intent.get(&server.name) {
                intent.insert(
                    server.name.clone(),
                    json!({
                        "desired": match d { Desired::Running => "running", Desired::Stopped => "stopped" },
                        "since": self.engine.intent.since(&server.name),
                    }),
                );
            }
        }
        json!({
            "statuses": statuses, "ops": ops, "recovery": recovery, "intent": intent,
            "streams": self.hub.count(),
            "at": crate::identity::now_ms(),
        })
    }

    /// Start everything that runs on its own: adopt the servers already running, poll, watch for crashes, forward changes to
    /// the streams, start the servers set to start with the panel, let go of locks Node stopped renewing.
    pub fn spawn_background(self: &Arc<Self>) {
        crate::hub::spawn_heartbeat(self.hub.clone());

        // Status updates are published by the Node app for now, which knows fields the engine does not yet (join address, session
        // name, tags); this is for when it is gone.
        if std::env::var("GP_RUST_STATUS_EVENTS").is_ok_and(|v| v == "1") {
            let mut changes = self.poller.subscribe();
            let me = self.clone();
            tokio::spawn(async move {
                loop {
                    match changes.recv().await {
                        Ok(change) => me.publish_status(&change),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
        }

        let me = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(5));
            loop {
                tick.tick().await;
                for name in me.leases.sweep() {
                    tracing::warn!(server = %name, "a job lock held for the Node app expired and was released");
                }
                // A stream outlives its sign-in only until the next look.
                let now = crate::identity::now_ms();
                me.hub.drop_where(|v| {
                    v.sid
                        .as_deref()
                        .is_some_and(|sid| me.state.sessions.find(sid, now).is_none())
                });
            }
        });

        let me = self.clone();
        tokio::spawn(async move {
            // Servers that were running before this daemon started are taken over first, so polling and crash watching
            // see them from the first look.
            for (name, found) in adopt::adopt_all(&me.engine).await {
                if let Some(pid) = found.pid() {
                    tracing::info!(server = %name, pid, ?found, "adopted a running server");
                }
            }
            let every = Duration::from_millis(u64::from(me.settings.poll_interval_ms()));
            me.poller.clone().spawn_loop(every);
            me.supervisor.clone().spawn_loop(WATCH_EVERY);
            tokio::time::sleep(AUTOSTART_AFTER).await;
            me.supervisor.start_auto_start_servers().await;
        });
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn guests_are_shown_only_the_public_fields() {
        let full = json!({
            "type": "minecraft", "online": true, "playerCount": 2, "playerList": ["a"],
            "maxplayers": 10, "port": 25565, "rconPassword": "secret", "serverPassword": "x", "lastChecked": 5,
        });
        let guest = sanitize_for_guest(&full);
        assert_eq!(guest["playerCount"], 2);
        assert_eq!(guest["port"], 25565);
        assert!(guest.get("rconPassword").is_none());
        assert!(guest.get("serverPassword").is_none());
        assert!(guest.get("lastChecked").is_none());
    }

    #[test]
    fn the_feed_hands_out_what_came_after_a_number() {
        let feed = Feed::default();
        feed.push(json!({"n": 1}));
        feed.push(json!({"n": 2}));
        let (all, last) = feed.after(0);
        assert_eq!((all.len(), last), (2, 2));
        let (rest, _) = feed.after(1);
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0]["event"]["n"], 2);
        assert!(feed.after(2).0.is_empty());
    }

    #[test]
    fn the_feed_forgets_the_oldest() {
        let feed = Feed::default();
        for i in 0..(FEED_KEEP + 10) {
            feed.push(json!({ "i": i }));
        }
        let (events, last) = feed.after(0);
        assert_eq!(events.len(), FEED_KEEP);
        assert_eq!(last as usize, FEED_KEEP + 10);
    }

    #[test]
    fn a_lease_keeps_the_server_locked_until_released_or_expired() {
        let ops = Ops::new(None);
        let leases = Leases::default();
        let token = leases.add("S", ops.try_acquire("S", "backup").unwrap());
        assert!(ops.try_acquire("S", "restart").is_err());
        assert!(leases.renew(&token));
        assert_eq!(leases.cancelled(&token), Some(false));
        ops.cancel("S");
        assert_eq!(leases.cancelled(&token), Some(true));
        assert!(leases.relabel(&token, "restore"));
        assert_eq!(ops.current("S").as_deref(), Some("restore"));
        assert!(leases.release(&token));
        assert!(!leases.release(&token));
        assert!(ops.try_acquire("S", "restart").is_ok());

        // One that is not renewed is let go.
        let token = leases.add("T", ops.try_acquire("T", "update").unwrap());
        {
            let mut map = leases.map();
            map.get_mut(&token).unwrap().expires = Instant::now();
        }
        assert_eq!(leases.sweep(), vec!["T".to_string()]);
        assert!(ops.try_acquire("T", "x").is_ok());
        assert!(!leases.renew(&token));
    }
}
