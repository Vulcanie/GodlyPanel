//! Fakes and a harness for the update tests. Process control, backups, the build source and the notifier are fakes; the
//! SteamCMD run is the real driver against `fakesteamcmd`, whose scenario is set per test.

#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gp_install::build_tracker::{AppInfoSource, BoxFuture, BuildError};
use gp_install::servers_store::ServerStore;
use gp_install::steamcmd::{exe_name, SteamError};
use gp_install::update::{
    BackupClient, BackupOutcome, Deps, ServerControl, Tuning, UpdatePaths, UpdateService,
};
use gp_process::activity::Activity;
use gp_process::ops::Ops;
use serde_json::{json, Value};

pub const APP_ID: &str = "896660";

/// A process control that does not start programs: it records calls and keeps a running flag per server.
#[derive(Default)]
pub struct FakeControl {
    pub running: Mutex<HashMap<String, bool>>,
    /// Servers that ignore a stop request.
    pub stuck: Mutex<HashSet<String>>,
    /// Servers whose start fails.
    pub start_fail: Mutex<HashSet<String>>,
    pub calls: Mutex<Vec<String>>,
}

impl FakeControl {
    pub fn set_running(&self, name: &str, running: bool) {
        self.running
            .lock()
            .unwrap()
            .insert(name.to_string(), running);
    }

    pub fn is_up(&self, name: &str) -> bool {
        self.running
            .lock()
            .unwrap()
            .get(name)
            .copied()
            .unwrap_or(false)
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl ServerControl for FakeControl {
    fn is_running<'a>(&'a self, name: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { self.is_up(name) })
    }

    fn stop<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("stop {name}"));
            if !self.stuck.lock().unwrap().contains(name) {
                self.set_running(name, false);
            }
            Ok(())
        })
    }

    fn start<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("start {name}"));
            if self.start_fail.lock().unwrap().contains(name) {
                return Err("the port is taken".to_string());
            }
            self.set_running(name, true);
            Ok(())
        })
    }
}

/// Backups that succeed unless told otherwise.
#[derive(Default)]
pub struct FakeBackups {
    pub fail_backup: Mutex<HashSet<String>>,
    pub fail_restore: Mutex<bool>,
    pub calls: Mutex<Vec<String>>,
}

impl FakeBackups {
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl BackupClient for FakeBackups {
    fn pre_update<'a>(&'a self, name: &'a str) -> BoxFuture<'a, BackupOutcome> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(format!("backup {name}"));
            if self.fail_backup.lock().unwrap().contains(name) {
                return BackupOutcome::Failed("disk full".to_string());
            }
            BackupOutcome::Taken(format!("bk-{name}"))
        })
    }

    fn restore<'a>(
        &'a self,
        name: &'a str,
        backup_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push(format!("restore {name} {backup_id}"));
            if *self.fail_restore.lock().unwrap() {
                return Err("the backup is gone".to_string());
            }
            Ok(())
        })
    }
}

/// The build source for the check: a fixed `app_info_print` text, or a failure.
pub struct FakeAppInfo {
    pub text: Mutex<Result<String, String>>,
}

impl FakeAppInfo {
    pub fn new(text: Result<String, String>) -> Self {
        Self {
            text: Mutex::new(text),
        }
    }

    pub fn set(&self, text: Result<String, String>) {
        *self.text.lock().unwrap() = text;
    }
}

impl AppInfoSource for FakeAppInfo {
    fn app_info(&self, _exe: &Path, _app_id: u32) -> BoxFuture<'_, Result<String, BuildError>> {
        let text = self.text.lock().unwrap().clone();
        Box::pin(async move {
            text.map_err(|message| BuildError::Steam(SteamError::Failed { message }))
        })
    }
}

/// The `app_info_print` text for an app whose public branch is on `build`.
pub fn app_info_text(build: &str) -> String {
    format!(
        "AppID : {APP_ID}, change number : 1\n\"{APP_ID}\"\n{{\n\t\"common\"\n\t{{\n\t\t\"name\" \"Valheim\"\n\t}}\n\t\"depots\"\n\t{{\n\t\t\"branches\"\n\t\t{{\n\t\t\t\"public\"\n\t\t\t{{\n\t\t\t\t\"buildid\"\t\t\"{build}\"\n\t\t\t}}\n\t\t\t\"beta\"\n\t\t\t{{\n\t\t\t\t\"buildid\"\t\t\"{build}9\"\n\t\t\t}}\n\t\t}}\n\t}}\n}}\n"
    )
}

#[derive(Default)]
pub struct FakeNotifier {
    pub alerts: Mutex<Vec<String>>,
    pub broadcasts: Mutex<Vec<(String, String)>>,
}

impl FakeNotifier {
    pub fn alerts(&self) -> Vec<String> {
        self.alerts.lock().unwrap().clone()
    }

    pub fn broadcasts(&self) -> Vec<(String, String)> {
        self.broadcasts.lock().unwrap().clone()
    }
}

impl gp_install::auto_update::Notifier for FakeNotifier {
    fn alert<'a>(&'a self, message: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.alerts.lock().unwrap().push(message.to_string());
        })
    }

    fn broadcast<'a>(&'a self, server: &'a str, message: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.broadcasts
                .lock()
                .unwrap()
                .push((server.to_string(), message.to_string()));
        })
    }
}

/// A data folder with the fake SteamCMD in place, a service wired to fakes, and helpers to add servers.
pub struct Harness {
    pub dir: tempfile::TempDir,
    pub data: PathBuf,
    pub steam_exe: PathBuf,
    pub control: Arc<FakeControl>,
    pub backups: Arc<FakeBackups>,
    pub fake_info: Arc<FakeAppInfo>,
    pub notifier: Arc<FakeNotifier>,
    pub service: Arc<UpdateService>,
    pub ops: Ops,
    pub paths: UpdatePaths,
}

impl Harness {
    pub fn steam_dir(&self) -> PathBuf {
        self.steam_exe.parent().unwrap().to_path_buf()
    }

    /// How many SteamCMD update runs have happened.
    pub fn steam_runs(&self) -> usize {
        std::fs::read_to_string(self.steam_dir().join("runs.txt"))
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or(0)
    }

    /// The install folder of a server.
    pub fn install_dir(&self, name: &str) -> PathBuf {
        self.dir.path().join("servers").join(name)
    }

    /// Adds a Valheim-like server with an installed build of `100`. `extra` is merged over the defaults.
    pub async fn add_server(&self, name: &str, extra: Value) {
        let install = self.install_dir(name);
        write_manifest(&install, "100");
        let mut entry = json!({
            "name": name,
            "type": "valheim",
            "updateAppId": APP_ID,
            "installDir": install.to_string_lossy(),
            "steamCmdPath": self.steam_exe.to_string_lossy(),
            "autoUpdate": false,
        });
        if let (Value::Object(base), Value::Object(more)) = (&mut entry, extra) {
            for (key, value) in more {
                base.insert(key, value);
            }
        }
        self.service.store().add(entry).await.unwrap();
    }

    pub fn history(&self, name: &str) -> Vec<Value> {
        self.service.history_list(name)
    }

    pub fn build_state(&self) -> Option<Value> {
        let text = std::fs::read_to_string(&self.paths.build_state_file).ok()?;
        serde_json::from_str(&text).ok()
    }
}

/// Writes a Steam app manifest with the given build, as an install folder would have.
pub fn write_manifest(install: &Path, build: &str) {
    let steamapps = install.join("steamapps");
    std::fs::create_dir_all(&steamapps).unwrap();
    let text = format!(
        "\"AppState\"\n{{\n\t\"appid\"\t\t\"{APP_ID}\"\n\t\"buildid\"\t\t\"{build}\"\n}}\n"
    );
    std::fs::write(steamapps.join(format!("appmanifest_{APP_ID}.acf")), text).unwrap();
}

pub async fn harness(scenario: &str) -> Harness {
    harness_with(scenario, Tuning::default(), false, None).await
}

/// A harness with its own tuning, the backup default, and optionally a different build source.
pub async fn harness_with(
    scenario: &str,
    tuning: Tuning,
    backup_default: bool,
    source: Option<Arc<dyn AppInfoSource>>,
) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(data.join("state")).unwrap();
    let steam_dir = data.join("tools").join("steamcmd");
    std::fs::create_dir_all(&steam_dir).unwrap();
    let steam_exe = steam_dir.join(exe_name());
    std::fs::copy(env!("CARGO_BIN_EXE_fakesteamcmd"), &steam_exe).unwrap();
    std::fs::write(steam_dir.join("scenario.txt"), scenario).unwrap();
    std::fs::write(steam_dir.join("app_info.txt"), app_info_text("100")).unwrap();

    let control = Arc::new(FakeControl::default());
    let backups = Arc::new(FakeBackups::default());
    let fake_info = Arc::new(FakeAppInfo::new(Ok(app_info_text("100"))));
    let notifier = Arc::new(FakeNotifier::default());
    let ops = Ops::new(None);
    let store = ServerStore::open(data.join("servers.json")).await.unwrap();
    let paths = UpdatePaths::for_data_dir(&data);
    let info: Arc<dyn AppInfoSource> = match source {
        Some(source) => source,
        None => fake_info.clone(),
    };
    let service = UpdateService::new(Deps {
        store: Arc::new(store),
        ops: ops.clone(),
        control: control.clone(),
        backups: backups.clone(),
        app_info: info,
        activity: Arc::new(Activity::new(data.join("activity.jsonl"), None)),
        paths: paths.clone(),
        backup_policy: Arc::new(move |_| backup_default),
    })
    .with_tuning(tuning);

    Harness {
        dir,
        data,
        steam_exe,
        control,
        backups,
        fake_info,
        notifier,
        service: Arc::new(service),
        ops,
        paths,
    }
}

/// A tuning with short waits, for tests that wait on a stop or a health check.
pub fn quick_tuning() -> Tuning {
    Tuning {
        steam_timeout: Duration::from_secs(60),
        stop_timeout: Duration::from_millis(300),
        stop_poll: Duration::from_millis(10),
        stop_retry: Duration::from_secs(60),
        health_timeout: Duration::from_millis(300),
        health_poll: Duration::from_millis(10),
    }
}

pub fn read_json_file(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}
