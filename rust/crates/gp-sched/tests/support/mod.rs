//! Shared test doubles: a clock that moves only when told, an executor that
//! records what it was asked to do, a sink that keeps events, and fixed zones.
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Barrier, Mutex};

use chrono::TimeZone;
use gp_sched::runner::{Clock, Event, EventSink, Executor, Outcome, Scheduler};
use gp_sched::schedule::{iso_from_ms, utf16_prefix, ChronoZone, Task, Zone};
use tempfile::TempDir;

pub const MIN: i64 = 60_000;
pub const HOUR: i64 = 60 * MIN;
pub const DAY: i64 = 24 * HOUR;

/// Epoch ms of a wall-clock time in a zone.
pub fn at<Tz: TimeZone>(tz: &Tz, y: i32, m: u32, d: u32, h: u32, mi: u32) -> i64 {
    tz.with_ymd_and_hms(y, m, d, h, mi, 0)
        .earliest()
        .unwrap()
        .timestamp_millis()
}

pub fn iso(ms: i64) -> String {
    iso_from_ms(ms).unwrap()
}

pub fn berlin() -> ChronoZone<chrono_tz::Tz> {
    ChronoZone(chrono_tz::Europe::Berlin)
}

pub fn new_york() -> ChronoZone<chrono_tz::Tz> {
    ChronoZone(chrono_tz::America::New_York)
}

pub fn lord_howe() -> ChronoZone<chrono_tz::Tz> {
    ChronoZone(chrono_tz::Australia::Lord_Howe)
}

pub fn shared_zone<Z: Zone + 'static>(zone: Z) -> Arc<dyn Zone> {
    Arc::new(zone)
}

/// A clock that moves only when told to, or when something sleeps on it.
#[derive(Clone)]
pub struct FakeClock(Arc<AtomicI64>);

impl FakeClock {
    pub fn new(ms: i64) -> FakeClock {
        FakeClock(Arc::new(AtomicI64::new(ms)))
    }

    pub fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }

    pub fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    fn sleep_ms(&self, ms: u64) {
        self.0.fetch_add(ms as i64, Ordering::SeqCst);
    }
}

/// What the fake games and the fake panel have seen and done.
pub struct World {
    pub servers: Vec<String>,
    pub running: HashSet<String>,
    /// When set, `is_running` answers true for this many calls, then false.
    pub running_limit: Option<usize>,
    pub running_calls: usize,
    pub updatable: HashSet<String>,
    pub rcon: HashSet<String>,
    pub log: Vec<String>,
    pub warnings: Vec<String>,
    /// How long a backup takes on the fake clock.
    pub backup_ms: i64,
    pub backup_unchanged: bool,
    pub restart_ok: bool,
    pub clock: Option<FakeClock>,
    /// Barriers a backup waits on: "started" then "release".
    pub gate: Option<(Arc<Barrier>, Arc<Barrier>)>,
}

impl World {
    pub fn new(servers: &[&str]) -> World {
        World {
            servers: servers.iter().map(|s| s.to_string()).collect(),
            running: HashSet::new(),
            running_limit: None,
            running_calls: 0,
            updatable: HashSet::new(),
            rcon: HashSet::new(),
            log: Vec::new(),
            warnings: Vec::new(),
            backup_ms: 0,
            backup_unchanged: false,
            restart_ok: true,
            clock: None,
            gate: None,
        }
    }
}

#[derive(Clone)]
pub struct FakeExec(pub Arc<Mutex<World>>);

impl Executor for FakeExec {
    fn server_names(&self) -> Vec<String> {
        self.0.lock().unwrap().servers.clone()
    }

    fn is_running(&self, server: &str) -> bool {
        let mut world = self.0.lock().unwrap();
        world.running_calls += 1;
        match world.running_limit {
            Some(limit) => world.running_calls <= limit && world.running.contains(server),
            None => world.running.contains(server),
        }
    }

    fn has_update(&self, server: &str) -> bool {
        self.0.lock().unwrap().updatable.contains(server)
    }

    fn warn_players(&self, server: &str, text: &str) {
        self.0
            .lock()
            .unwrap()
            .warnings
            .push(format!("{server}: {text}"));
    }

    fn backup(&self, server: &str, _task: &Task) -> Outcome {
        let gate = self.0.lock().unwrap().gate.clone();
        if let Some((started, release)) = gate {
            started.wait();
            release.wait();
        }
        let mut world = self.0.lock().unwrap();
        world.log.push(format!("backup {server}"));
        if let Some(clock) = world.clock.clone() {
            clock.advance(world.backup_ms);
        }
        if world.backup_unchanged {
            Outcome::ok("no changes since last backup, skipped")
        } else {
            Outcome::ok("backed up")
        }
    }

    fn restart(&self, server: &str) -> Outcome {
        let mut world = self.0.lock().unwrap();
        world.log.push(format!("restart {server}"));
        if world.restart_ok {
            Outcome::ok("")
        } else {
            Outcome::failed("The restart ran, but the server did not come back online afterwards. Check its Logs tab.")
        }
    }

    fn update(&self, server: &str) -> Outcome {
        self.0.lock().unwrap().log.push(format!("update {server}"));
        Outcome::ok("")
    }

    fn announce(&self, server: &str, message: &str) -> Outcome {
        let mut world = self.0.lock().unwrap();
        if world.rcon.contains(server) {
            world.log.push(format!("broadcast {message}"));
            Outcome::ok(format!("announced \"{}\"", utf16_prefix(message, 60)))
        } else {
            Outcome::failed("couldn't announce: RCON isn't set up for this server")
        }
    }

    fn command(&self, server: &str, command: &str) -> Outcome {
        let mut world = self.0.lock().unwrap();
        if world.rcon.contains(server) {
            world.log.push(format!("rcon: {command}"));
            Outcome::ok("sent (no reply)")
        } else {
            Outcome::failed("RCON isn't set up for this server")
        }
    }
}

#[derive(Clone, Default)]
pub struct RecordingSink(pub Arc<Mutex<Vec<Event>>>);

impl EventSink for RecordingSink {
    fn emit(&self, event: Event) {
        self.0.lock().unwrap().push(event);
    }
}

impl RecordingSink {
    pub fn events(&self) -> Vec<Event> {
        self.0.lock().unwrap().clone()
    }
}

/// A scheduler on a temp file, with fake time, world and events.
pub struct Rig {
    pub dir: TempDir,
    pub path: PathBuf,
    pub clock: FakeClock,
    pub world: Arc<Mutex<World>>,
    pub sink: RecordingSink,
    pub sched: Arc<Scheduler<FakeClock, FakeExec>>,
}

pub fn rig(zone: Arc<dyn Zone>, start: i64, servers: &[&str]) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schedules.json");
    let clock = FakeClock::new(start);
    let mut world = World::new(servers);
    world.clock = Some(clock.clone());
    let world = Arc::new(Mutex::new(world));
    let sink = RecordingSink::default();
    let sched = Arc::new(Scheduler::open(
        path.clone(),
        clock.clone(),
        zone,
        FakeExec(Arc::clone(&world)),
        Arc::new(sink.clone()),
    ));
    Rig {
        dir,
        path,
        clock,
        world,
        sink,
        sched,
    }
}

impl Rig {
    /// Moves time to `now` and runs one tick, waiting for any runs it started.
    pub fn tick(&self, now: i64) {
        self.clock.set(now);
        for handle in Arc::clone(&self.sched).tick(now) {
            handle.join().unwrap();
        }
    }

    pub fn task(&self, id: &str) -> gp_sched::runner::TaskView {
        self.sched
            .list()
            .into_iter()
            .find(|v| v.task.id == id)
            .unwrap()
    }

    pub fn log(&self) -> Vec<String> {
        self.world.lock().unwrap().log.clone()
    }
}
