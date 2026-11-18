//! Crash recovery, waits and broadcasting against the fake game.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gp_core::paths::DataDirs;
use gp_games::Profiles;
use gp_process::activity::Activity;
use gp_process::control::{Engine, Tuning};
use gp_process::entry::ServerEntry;
use gp_process::lifecycle::{self, Waits};
use gp_process::ops::Ops;
use gp_process::options::OptionsStore;
use gp_process::poll::Poller;
use gp_process::settings::SettingsStore;
use gp_process::supervisor::Supervisor;
use serde_json::json;

const FAKEGAME: &str = env!("CARGO_BIN_EXE_fakegame");

fn image_name() -> &'static str {
    if cfg!(windows) {
        "fakegame.exe"
    } else {
        "fakegame"
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Fixture {
    root: tempfile::TempDir,
    dirs: DataDirs,
    engine: Arc<Engine>,
}

impl Fixture {
    fn new() -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let dirs = DataDirs::new(root.path().join("data"), root.path().join("secrets"), None);
        let profiles = Profiles::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../games/runtime/profiles.toml"),
        )
        .unwrap();
        let mut engine = Engine::new(&dirs, Arc::new(profiles), Ops::new(None));
        engine.default_window_mode = Arc::new(|| "windowless".to_string());
        engine.tuning = Tuning {
            early_exit_window: Duration::from_millis(1500),
            poll: Duration::from_millis(100),
            save_settle: Duration::from_millis(50),
            rcon_stop_timeout: Duration::from_secs(3),
            rcon_command_timeout: Duration::from_secs(3),
            telnet_timeout: Duration::from_secs(1),
            telnet_settle: Duration::from_millis(50),
            grace_override: Some(Duration::from_secs(2)),
            script_window: Duration::from_millis(1500),
        };
        Fixture {
            root,
            dirs,
            engine: Arc::new(engine),
        }
    }

    fn server_dir(&self, name: &str) -> PathBuf {
        let dir = self.root.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(FAKEGAME, dir.join(image_name())).unwrap();
        dir
    }

    fn entry(&self, name: &str, dir: &Path, rcon: u16) -> ServerEntry {
        let exe = dir.join(image_name());
        let argv = vec![
            "--home".to_string(),
            dir.to_string_lossy().into_owned(),
            "--rcon".into(),
            rcon.to_string(),
        ];
        serde_json::from_value(json!({
            "name": name, "type": "conan", "method": "rcon",
            "rconPort": rcon, "rconPassword": "pw", "processName": image_name(),
            "installDir": dir.to_string_lossy(),
            "launch": { "exe": exe.to_string_lossy(), "argv": argv, "cwd": dir.to_string_lossy() },
        }))
        .unwrap()
    }

    /// Publish the servers and their options the way the Node app writes them.
    fn publish(
        &self,
        entries: &[&ServerEntry],
        options: serde_json::Value,
        config: serde_json::Value,
    ) {
        let data = self.root.path().join("data");
        std::fs::create_dir_all(data.join("state")).unwrap();
        let list: Vec<serde_json::Value> = entries
            .iter()
            .map(|e| {
                json!({
                    "name": e.name, "type": e.kind, "method": e.method,
                    "rconPort": e.rcon_port, "rconPassword": e.rcon_password,
                    "processName": e.process_name, "installDir": e.install_dir,
                    "launch": e.launch.as_ref().map(|l| json!({
                        "exe": l.exe, "argv": l.argv, "cwd": l.cwd,
                    })),
                })
            })
            .collect();
        std::fs::write(
            data.join("servers.json"),
            json!({ "servers": list }).to_string(),
        )
        .unwrap();
        std::fs::write(
            data.join("state").join("server-options.json"),
            options.to_string(),
        )
        .unwrap();
        std::fs::write(data.join("config.json"), config.to_string()).unwrap();
    }

    fn activity_text(&self) -> String {
        std::fs::read_to_string(self.root.path().join("data/state/activity.jsonl"))
            .unwrap_or_default()
    }

    fn supervisor(&self) -> (Arc<Supervisor>, Arc<Poller>) {
        let poller = Arc::new(Poller::new(self.engine.clone()));
        let data = self.root.path().join("data");
        let mut sup = Supervisor::new(
            self.engine.clone(),
            poller.clone(),
            OptionsStore::new(data.join("state/server-options.json")),
            SettingsStore::new(self.dirs.config_path()),
            Activity::new(data.join("state/activity.jsonl"), None),
        );
        sup.waits = fast_waits();
        (Arc::new(sup), poller)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let root = self.root.path().to_string_lossy().into_owned();
        for p in gp_platform::find_by_name(image_name()) {
            if p.exe
                .as_ref()
                .is_some_and(|e| e.to_string_lossy().starts_with(&root))
            {
                gp_platform::kill_tree(p.pid);
            }
        }
    }
}

fn fast_waits() -> Waits {
    Waits {
        stop_timeout: Duration::from_secs(20),
        start_timeout: Duration::from_secs(20),
        every: Duration::from_millis(100),
        dead_after: Duration::from_secs(1),
    }
}

async fn wait_for<F: Fn() -> bool>(cond: F, secs: u64) -> bool {
    let end = tokio::time::Instant::now() + Duration::from_secs(secs);
    while tokio::time::Instant::now() < end {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    cond()
}

fn running_in(dir: &Path) -> bool {
    let root = dir.to_string_lossy().into_owned();
    gp_platform::find_by_name(image_name()).iter().any(|p| {
        p.exe
            .as_ref()
            .is_some_and(|e| e.to_string_lossy().starts_with(&root))
    })
}

#[tokio::test]
async fn a_server_that_dies_is_restarted_once_it_had_been_seen_online() {
    let fx = Fixture::new();
    let dir = fx.server_dir("crashy");
    let entry = fx.entry("Crashy", &dir, free_port());
    fx.publish(
        &[&entry],
        json!({ "Crashy": { "autoRestart": true } }),
        json!({ "recovery": { "graceSec": 5, "maxRestarts": 3, "windowMin": 15, "startupGraceMin": 10 } }),
    );
    let (sup, poller) = fx.supervisor();

    fx.engine.start(&entry).await.unwrap();
    assert!(
        lifecycle::wait_until_online(&fx.engine, &poller, &entry, &fast_waits(), &|| false).await,
        "it never came online"
    );
    let t0 = 1_000_000_000_000u64;
    sup.check_once(t0).await;
    assert!(sup.recovery_state("Crashy").seen_up);

    // It dies behind the panel's back.
    let pid = fx.engine.pids.live_pid("Crashy").unwrap();
    gp_platform::kill_tree(pid);
    assert!(wait_for(|| !running_in(&dir), 10).await);
    poller.poll_now("Crashy").await;

    sup.check_once(t0 + 1000).await; // down, within the grace period
    assert!(!fx.activity_text().contains("server.crashed"));
    sup.check_once(t0 + 120_000).await; // past it: restart
    assert!(
        wait_for(|| fx.activity_text().contains("server.restarted.auto"), 15).await,
        "{}",
        fx.activity_text()
    );
    assert!(fx.activity_text().contains("server.crashed"));
    assert!(wait_for(|| running_in(&dir), 10).await);
    assert_eq!(sup.recovery_state("Crashy").restarts_in_window, 1);
}

#[tokio::test]
async fn a_server_that_was_stopped_on_purpose_is_left_down() {
    let fx = Fixture::new();
    let dir = fx.server_dir("calm");
    let entry = fx.entry("Calm", &dir, free_port());
    fx.publish(
        &[&entry],
        json!({ "Calm": { "autoRestart": true } }),
        json!({ "recovery": { "graceSec": 5 } }),
    );
    let (sup, poller) = fx.supervisor();
    fx.engine.start(&entry).await.unwrap();
    assert!(
        lifecycle::wait_until_online(&fx.engine, &poller, &entry, &fast_waits(), &|| false).await
    );
    sup.check_once(1_000_000_000_000).await;

    let was_running = lifecycle::stop_and_wait(&fx.engine, &poller, &entry, &fast_waits())
        .await
        .unwrap();
    assert!(was_running);
    assert!(!running_in(&dir));
    poller.poll_now("Calm").await;
    sup.check_once(1_000_000_000_000 + 60_000).await;
    sup.check_once(1_000_000_000_000 + 120_000).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!running_in(&dir), "a deliberate stop was undone");
    assert!(!fx.activity_text().contains("server.crashed"));
}

#[tokio::test]
async fn stop_and_wait_on_a_server_that_is_not_running_is_a_no_op() {
    let fx = Fixture::new();
    let dir = fx.server_dir("idle");
    let entry = fx.entry("Idle", &dir, free_port());
    fx.publish(&[&entry], json!({}), json!({}));
    let (_, poller) = fx.supervisor();
    assert!(
        !lifecycle::stop_and_wait(&fx.engine, &poller, &entry, &fast_waits())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn start_and_wait_comes_back_online_and_broadcast_reaches_the_game() {
    let fx = Fixture::new();
    let dir = fx.server_dir("chat");
    let entry = fx.entry("Chat", &dir, free_port());
    fx.publish(&[&entry], json!({}), json!({}));
    let (_, poller) = fx.supervisor();
    assert!(
        lifecycle::start_and_wait(&fx.engine, &poller, &entry, &fast_waits(), &|| false)
            .await
            .unwrap()
    );
    let sent = lifecycle::broadcast(&fx.engine, &entry, "hello").await;
    assert!(sent.sent, "{:?}", sent.reason);

    let mut other = entry.clone();
    other.kind = "nothing-special".into();
    let not_sent = lifecycle::broadcast(&fx.engine, &other, "hello").await;
    assert!(!not_sent.sent);
    lifecycle::stop_and_wait(&fx.engine, &poller, &entry, &fast_waits())
        .await
        .unwrap();
}

#[tokio::test]
async fn servers_set_to_start_with_the_panel_are_started_unless_running() {
    let fx = Fixture::new();
    let a_dir = fx.server_dir("auto-a");
    let b_dir = fx.server_dir("auto-b");
    let a = fx.entry("AutoA", &a_dir, free_port());
    let b = fx.entry("AutoB", &b_dir, free_port());
    fx.publish(
        &[&a, &b],
        json!({ "AutoA": { "autoStart": true }, "AutoB": { "autoStart": false } }),
        json!({ "startup": { "autoStartDelaySec": 0 } }),
    );
    let (sup, _) = fx.supervisor();
    sup.start_auto_start_servers().await;
    assert!(wait_for(|| running_in(&a_dir), 10).await);
    assert!(!running_in(&b_dir));
    assert!(fx.activity_text().contains("server.autostarted"));
}
