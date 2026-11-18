//! Starting and stopping a real (fake) game through the engine: the lifecycle the control routes drive.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use gp_core::paths::DataDirs;
use gp_games::Profiles;
use gp_process::control::{Engine, Tuning};
use gp_process::entry::ServerEntry;
use gp_process::intent::Desired;
use gp_process::ops::Ops;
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

/// One test's data folder and engine. Each server folder holds its own copy of the program, so programs of different servers
/// are told apart by where they run from.
struct Fixture {
    root: tempfile::TempDir,
    engine: Engine,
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
        engine.tuning = Tuning {
            early_exit_window: Duration::from_millis(1500),
            poll: Duration::from_millis(100),
            save_settle: Duration::from_millis(50),
            rcon_stop_timeout: Duration::from_secs(3),
            rcon_command_timeout: Duration::from_secs(3),
            telnet_timeout: Duration::from_secs(1),
            telnet_settle: Duration::from_millis(50),
            grace_override: Some(Duration::from_secs(2)),
        };
        Fixture { root, engine }
    }

    fn server_dir(&self, name: &str) -> PathBuf {
        let dir = self.root.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(FAKEGAME, dir.join(image_name())).unwrap();
        dir
    }

    /// An entry that launches the fake game from `dir`.
    fn entry(&self, name: &str, dir: &Path, rcon: Option<u16>) -> ServerEntry {
        let exe = dir.join(image_name());
        let mut argv: Vec<String> = vec!["--home".into(), dir.to_string_lossy().into_owned()];
        if let Some(port) = rcon {
            argv.extend(["--rcon".into(), port.to_string()]);
        }
        serde_json::from_value(json!({
            "name": name,
            "type": "conan",
            "rconPort": rcon,
            "rconPassword": if rcon.is_some() { json!("pw") } else { json!(null) },
            "processName": image_name(),
            "installDir": dir.to_string_lossy(),
            "launch": { "exe": exe.to_string_lossy(), "argv": argv, "cwd": dir.to_string_lossy() },
        }))
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Whatever a failed test left running must not outlive it.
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

async fn wait_for(mut cond: impl FnMut() -> bool, secs: u64) -> bool {
    let end = tokio::time::Instant::now() + Duration::from_secs(secs);
    while tokio::time::Instant::now() < end {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    cond()
}

async fn wait_for_port(port: u16) -> bool {
    let end = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < end {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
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
async fn starts_then_stops_through_rcon() {
    let fx = Fixture::new();
    let dir = fx.server_dir("one");
    let port = free_port();
    let entry = fx.entry("One", &dir, Some(port));

    let started = fx.engine.start(&entry).await.unwrap();
    assert!(started.success);
    assert!(started.message.starts_with("One is starting"));
    assert_eq!(fx.engine.intent.get("One"), Some(Desired::Running));
    assert!(fx.engine.pids.live_pid("One").is_some());
    assert!(wait_for_port(port).await, "the fake game never listened");
    assert!(running_in(&dir));

    fx.engine
        .send_rcon_command(&entry, "ListPlayers")
        .await
        .unwrap();

    let stopped = fx.engine.stop(&entry).await.unwrap();
    assert_eq!(stopped.message, "One stop command sent via RCON.");
    assert_eq!(fx.engine.intent.get("One"), Some(Desired::Stopped));
    assert!(fx.engine.pids.get("One").is_none(), "pid forgotten");
    assert!(
        wait_for(|| !running_in(&dir), 10).await,
        "game still running"
    );
    // The start wrote a header and the game's output into the log.
    let log = std::fs::read_to_string(fx.engine.log_path(&entry)).unwrap();
    assert!(log.contains("--- started "));
}

#[tokio::test]
async fn a_program_that_exits_at_once_is_reported_with_its_code() {
    let fx = Fixture::new();
    let dir = fx.server_dir("bad");
    let comspec = std::env::var("COMSPEC").unwrap_or_default();
    let (exe, argv): (&str, Vec<&str>) = if cfg!(windows) {
        (
            comspec.as_str(),
            vec!["/d", "/c", "echo broken config & exit 3"],
        )
    } else {
        ("/bin/sh", vec!["-c", "echo broken config; exit 3"])
    };
    let entry: ServerEntry = serde_json::from_value(json!({
        "name": "Bad", "type": "conan", "installDir": dir.to_string_lossy(),
        "launch": { "exe": exe, "argv": argv, "cwd": dir.to_string_lossy() },
    }))
    .unwrap();
    let err = fx.engine.start(&entry).await.unwrap_err();
    assert_eq!(err.status, 500);
    assert!(
        err.message.contains("exited straight away (code 3)"),
        "{}",
        err.message
    );
    assert!(err.message.contains("broken config"), "{}", err.message);
    assert!(fx.engine.pids.get("Bad").is_none());
}

#[tokio::test]
async fn a_missing_program_or_launch_is_an_error() {
    let fx = Fixture::new();
    let dir = fx.server_dir("none");
    let entry: ServerEntry = serde_json::from_value(json!({
        "name": "None", "type": "conan", "installDir": dir.to_string_lossy(),
        "launch": { "exe": dir.join("nope").to_string_lossy(), "argv": [], "cwd": dir.to_string_lossy() },
    }))
    .unwrap();
    assert!(fx.engine.start(&entry).await.is_err());
    let no_launch: ServerEntry =
        serde_json::from_value(json!({"name": "NoLaunch", "type": "conan"})).unwrap();
    assert!(fx.engine.start(&no_launch).await.is_err());
}

#[tokio::test]
async fn without_rcon_the_programs_own_process_is_closed() {
    let fx = Fixture::new();
    let dir = fx.server_dir("plain");
    let entry = fx.entry("Plain", &dir, Some(free_port()));
    fx.engine.start(&entry).await.unwrap();
    assert!(wait_for(|| running_in(&dir), 5).await);

    // No RCON in the entry: Stop has to go by the process.
    let mut no_rcon = entry.clone();
    no_rcon.rcon_port = None;
    no_rcon.rcon_password = None;
    let stopped = fx.engine.stop(&no_rcon).await.unwrap();
    assert!(
        stopped.message.contains("closed gracefully") || stopped.message.contains("force-stopped"),
        "{}",
        stopped.message
    );
    assert!(wait_for(|| !running_in(&dir), 10).await);
}

#[tokio::test]
async fn when_rcon_does_not_answer_the_process_is_closed_directly() {
    let fx = Fixture::new();
    let dir = fx.server_dir("hung");
    let entry = fx.entry("Hung", &dir, Some(free_port()));
    fx.engine.start(&entry).await.unwrap();
    assert!(wait_for(|| running_in(&dir), 5).await);

    // The entry names an RCON port nothing listens on.
    let mut wrong = entry.clone();
    wrong.rcon_port = Some(free_port());
    let stopped = fx.engine.stop(&wrong).await.unwrap();
    assert!(
        stopped
            .message
            .starts_with("RCON didn't answer, so the process was closed directly. "),
        "{}",
        stopped.message
    );
    assert!(wait_for(|| !running_in(&dir), 10).await);
}

#[tokio::test]
async fn rcon_failure_without_a_process_name_is_an_error() {
    let fx = Fixture::new();
    let dir = fx.server_dir("noname");
    let mut entry = fx.entry("NoName", &dir, Some(free_port()));
    entry.process_name = None;
    let err = fx.engine.stop(&entry).await.unwrap_err();
    assert!(
        err.message.starts_with("RCON command failed: "),
        "{}",
        err.message
    );
    assert!(
        err.message.ends_with("Is the server online?"),
        "{}",
        err.message
    );
}

#[tokio::test]
async fn another_servers_program_is_left_alone() {
    let fx = Fixture::new();
    let theirs = fx.server_dir("theirs");
    let mine = fx.server_dir("mine");
    // Started by hand, as a different server's program would be.
    let mut other: Child = Command::new(theirs.join(image_name()))
        .args([
            "--home",
            &theirs.to_string_lossy(),
            "--rcon",
            &free_port().to_string(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(wait_for(|| running_in(&theirs), 5).await);

    let entry = fx.entry("Mine", &mine, None);
    let err = fx.engine.stop(&entry).await.unwrap_err();
    assert_eq!(err.status, 409, "{}", err.message);
    assert!(err.message.contains("another server's"), "{}", err.message);
    assert!(
        other.try_wait().unwrap().is_none(),
        "the other server was touched"
    );

    let found = fx.engine.find_processes(&entry).await;
    assert!(found.owned.is_empty() && found.foreign.len() == 1);
    other.kill().unwrap();
    other.wait().unwrap();
}

#[tokio::test]
async fn stopping_something_that_is_not_running_says_so() {
    let fx = Fixture::new();
    let dir = fx.server_dir("idle");
    let entry = fx.entry("Idle", &dir, None);
    let out = fx.engine.stop(&entry).await.unwrap();
    assert_eq!(out.message, "Idle wasn't running.");
    let mut unconfigured = entry.clone();
    unconfigured.process_name = None;
    let err = fx.engine.stop(&unconfigured).await.unwrap_err();
    assert_eq!(err.message, "No stop method is configured for Idle.");
}

#[tokio::test]
async fn the_store_reads_entries_the_node_app_wrote() {
    let fx = Fixture::new();
    let dir = fx.server_dir("store");
    let path = fx.root.path().join("data").join("servers.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let entries = json!({ "servers": [
        { "name": "Stored", "type": "conan", "installDir": dir.to_string_lossy() }
    ] });
    std::fs::write(path, entries.to_string()).unwrap();
    assert_eq!(fx.engine.servers.get("Stored").unwrap().kind, "conan");
}
