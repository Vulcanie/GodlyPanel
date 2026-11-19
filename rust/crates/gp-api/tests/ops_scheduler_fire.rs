//! A schedule fires through the real executor: the scheduler runs on a fake clock over a live `OpsHost`, and a due backup
//! schedule makes a real backup on disk. A schedule that is too late is skipped, and one that is not yet due does nothing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use gp_api::content::ContentHost;
use gp_api::host::ProcessHost;
use gp_api::identity::{Auth, Identity};
use gp_api::ops_routes::scheduler_runtime::HostExecutor;
use gp_api::ops_routes::{backups, OpsHost};
use gp_api::state::AppState;
use gp_core::paths::DataDirs;
use gp_games::Profiles;
use gp_install::servers_store::ServerStore;
use gp_sched::runner::{Clock, Event, EventSink, Scheduler, CATCH_UP_MS};
use gp_sched::schedule::{iso_from_ms, system_zone, Zone};
use serde_json::{json, Value};
use tower::ServiceExt;

const MIN: i64 = 60_000;

/// A clock that moves only when told to.
#[derive(Clone)]
struct FakeClock(Arc<AtomicI64>);

impl FakeClock {
    fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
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

struct Events(std::sync::Mutex<Vec<String>>);

impl EventSink for Events {
    fn emit(&self, event: Event) {
        self.0.lock().unwrap().push(event.event_type.to_string());
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    host: Arc<OpsHost>,
    app: Router,
    data: std::path::PathBuf,
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let game = dir.path().join("game");
    let saved = game.join("Saved");
    std::fs::create_dir_all(&saved).unwrap();
    std::fs::write(saved.join("world.sav"), b"world bytes").unwrap();
    let dirs = DataDirs {
        data_dir: data.clone(),
        secrets_dir: dir.path().join("secrets"),
        ui_dir: None,
    };
    let state = Arc::new(AppState::open(dirs.clone()).unwrap());
    let servers = ServerStore::open(data.join("servers.json")).await.unwrap();
    servers
        .add(json!({"name": "Alpha", "type": "fake", "installDir": game.to_string_lossy()}))
        .await
        .unwrap();
    let shipped = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("games")
        .join("runtime")
        .join("profiles.toml");
    let profiles = Arc::new(Profiles::load(&shipped).unwrap());
    let process = ProcessHost::new(state.clone(), profiles);
    let content = ContentHost::new(state.clone(), dirs, servers, process.feed.clone());
    // No `spawn_background`: the only scheduler here is the one the test drives.
    let host = OpsHost::open(content, process, &dir.path().join("games"))
        .await
        .unwrap();
    let app = backups::routes(host.clone());
    let f = Fixture {
        _dir: dir,
        host,
        app,
        data,
    };
    let saved = game.join("Saved").to_string_lossy().into_owned();
    let (status, body) = call(
        &f.app,
        "PUT",
        "/api/server/Alpha/backups/settings",
        Some(json!({ "paths": [{ "path": saved, "label": "Saved" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    f
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    request = request.header("content-type", "application/json");
    let mut request = request
        .body(match body {
            Some(value) => Body::from(value.to_string()),
            None => Body::empty(),
        })
        .unwrap();
    request.extensions_mut().insert(Auth(Some(Identity {
        id: "u-test".into(),
        username: "tester".into(),
        role: "admin".into(),
        servers: None,
        server_roles: None,
        sid: "s-test".into(),
    })));
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn backups_of(f: &Fixture) -> Vec<Value> {
    let (_, overview) = call(&f.app, "GET", "/api/server/Alpha/backups", None).await;
    overview["backups"].as_array().cloned().unwrap_or_default()
}

/// Runs one tick at `now` and waits for the runs it started.
async fn tick(scheduler: &Arc<Scheduler<FakeClock, HostExecutor>>, now: i64) -> usize {
    let scheduler = scheduler.clone();
    tokio::task::spawn_blocking(move || {
        let handles = scheduler.tick(now);
        let started = handles.len();
        for handle in handles {
            handle.join().unwrap();
        }
        started
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_due_backup_schedule_makes_a_backup_and_a_late_one_is_skipped() {
    let f = fixture().await;
    let clock = FakeClock(Arc::new(AtomicI64::new(1_800_000_000_000)));
    let zone: Arc<dyn Zone> = Arc::new(system_zone());
    let events = Arc::new(Events(Default::default()));
    let sink: Arc<dyn EventSink> = events.clone();
    let scheduler = Arc::new(Scheduler::open(
        f.data.join("schedules-fake.json"),
        clock.clone(),
        zone,
        HostExecutor::new(&f.host),
        sink,
    ));

    let start = clock.now_ms();
    let due = start + 10 * MIN;
    let added = scheduler
        .add(&json!({
            "kind": "backup", "name": "Test run", "servers": ["Alpha"],
            "when": { "type": "once", "at": iso_from_ms(due).unwrap() }
        }))
        .unwrap();
    let id = added.task.id;

    // Not due yet: nothing starts and nothing is backed up.
    clock.set(due - MIN);
    assert_eq!(tick(&scheduler, due - MIN).await, 0);
    assert!(backups_of(&f).await.is_empty());

    // Due: the real executor runs a scheduled backup of the server.
    clock.set(due + MIN);
    assert_eq!(tick(&scheduler, due + MIN).await, 1);
    let made = backups_of(&f).await;
    assert_eq!(made.len(), 1, "{made:?}");
    assert_eq!(made[0]["kind"], "scheduled");
    let view = scheduler
        .list()
        .into_iter()
        .find(|v| v.task.id == id)
        .unwrap();
    assert_eq!(view.task.last_status.as_deref(), Some("ok"));
    assert!(!view.task.enabled, "a one-off switches itself off");

    // A second one-off that was due long ago is skipped, not run late.
    let skipped_due = due + 60 * MIN;
    let late = skipped_due + CATCH_UP_MS + MIN;
    let second = scheduler
        .add(&json!({
            "kind": "backup", "servers": ["Alpha"],
            "when": { "type": "once", "at": iso_from_ms(skipped_due).unwrap() }
        }))
        .unwrap()
        .task
        .id;
    clock.set(late);
    assert_eq!(tick(&scheduler, late).await, 0);
    assert_eq!(backups_of(&f).await.len(), 1);
    let view = scheduler
        .list()
        .into_iter()
        .find(|v| v.task.id == second)
        .unwrap();
    assert_eq!(view.task.last_status.as_deref(), Some("skipped"));
    assert!(events
        .0
        .lock()
        .unwrap()
        .iter()
        .any(|e| e == "schedule.skipped"));
}
