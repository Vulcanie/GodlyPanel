#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Restore, against the real archives and folders: a Node-made fixture with its paths rewritten, a backup made here,
//! and the refusals and rollbacks of `restoreBackup`. The ports are small fakes defined here.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use gp_backup::archive::{create_archive, extract_entry, list_names, read_manifest, ArchiveSpec};
use gp_backup::create::{create_backup, CreateRequest, Created, Deps, Made};
use gp_backup::layout::server_dir_name;
use gp_backup::listing::list_backups;
use gp_backup::ports::{
    BoxFuture, ConfigView, Disk, EventSink, RconSaver, SavePlan, ServerGate, ServerView, Settle,
};
use gp_backup::restore::{restore_backup, Files, RealFiles, RestoreRequest, RestoreResult};
use gp_backup::settings::{CustomPath, PanelBackupConfig, ServerBackupOptions};
use gp_backup::specs::Env;
use gp_backup::types::{BackupError, Format, Kind, Level};
use serde_json::Value;

/// A server whose process can be running, which records the start and stop calls.
struct Gate {
    running: Mutex<bool>,
    calls: Mutex<Vec<String>>,
}

impl Gate {
    fn new(running: bool) -> Self {
        Self {
            running: Mutex::new(running),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl ServerGate for Gate {
    fn is_running<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { *self.running.lock().unwrap() })
    }
    fn is_fully_stopped<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move { !*self.running.lock().unwrap() })
    }
    fn stop_and_wait<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push("stop".into());
            *self.running.lock().unwrap() = false;
            Ok(())
        })
    }
    fn start_and_wait<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push("start".into());
            *self.running.lock().unwrap() = true;
            Ok(true)
        })
    }
}

struct NoRcon;
impl RconSaver for NoRcon {
    fn save_plan<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, SavePlan> {
        Box::pin(async { SavePlan::default() })
    }
    fn send<'a>(&'a self, _name: &'a str, _command: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<(String, String, String)>>);

impl Events {
    fn kinds(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(k, _, _)| k.clone())
            .collect()
    }
}

impl EventSink for Events {
    fn event(&self, kind: &str, level: &str, _server: &str, message: &str, _data: Option<Value>) {
        self.0
            .lock()
            .unwrap()
            .push((kind.into(), level.into(), message.into()));
    }
    fn progress(&self, _server: &str, _phase: &str, _detail: Option<&str>) {}
}

/// A disk with a fixed amount free.
struct Room(u64);
impl Disk for Room {
    fn free_bytes(&self, _dir: &Path) -> Result<u64, String> {
        Ok(self.0)
    }
}

struct NoWait;
impl Settle for NoWait {
    fn settle(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

struct Config {
    panel: PanelBackupConfig,
    options: ServerBackupOptions,
}

impl ConfigView for Config {
    fn panel(&self) -> PanelBackupConfig {
        self.panel.clone()
    }
    fn server_options(&self, _server: &str) -> ServerBackupOptions {
        self.options.clone()
    }
}

/// Fails the `fail_on`-th extraction (1-based) and does the rest for real.
struct FailingExtract {
    inner: RealFiles,
    extracts: AtomicUsize,
    fail_on: usize,
}

impl Files for FailingExtract {
    fn exists(&self, path: &Path) -> bool {
        self.inner.exists(path)
    }
    fn create_dir_all(&self, path: &Path) -> std::io::Result<()> {
        self.inner.create_dir_all(path)
    }
    fn extract(&self, archive: &Path, leaf: &str, dest: &Path) -> Result<(), BackupError> {
        let n = self.extracts.fetch_add(1, Ordering::SeqCst) + 1;
        if n == self.fail_on {
            return Err(BackupError::new(
                "archive_failed",
                500,
                "the disk went away",
            ));
        }
        self.inner.extract(archive, leaf, dest)
    }
    fn rename(&self, from: &Path, to: &Path) -> std::io::Result<()> {
        self.inner.rename(from, to)
    }
    fn remove_all(&self, path: &Path) -> std::io::Result<()> {
        self.inner.remove_all(path)
    }
}

fn at(hours: i64) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-05-01T08:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
        + chrono::TimeDelta::seconds(3600 * hours)
}

/// One test's server, folders and ports. Backups go under `root/backups`.
struct Setup {
    root: PathBuf,
    gate: Gate,
    events: Events,
    disk: Room,
    min_free_gb: f64,
    options: ServerBackupOptions,
    env: Env,
}

impl Setup {
    fn new(root: &Path, options: ServerBackupOptions) -> Self {
        Self {
            root: root.to_path_buf(),
            gate: Gate::new(false),
            events: Events::default(),
            disk: Room(1 << 40),
            min_free_gb: 0.0,
            options,
            env: Env::default(),
        }
    }

    fn config(&self) -> Config {
        Config {
            panel: PanelBackupConfig {
                root: self.root.join("backups"),
                min_free_gb: self.min_free_gb,
                ..PanelBackupConfig::default()
            },
            options: self.options.clone(),
        }
    }

    fn deps<'a>(&'a self, config: &'a Config) -> Deps<'a> {
        Deps {
            gate: &self.gate,
            rcon: &NoRcon,
            events: &self.events,
            disk: &self.disk,
            settle: &NoWait,
            config,
            env: &self.env,
        }
    }

    async fn back_up(&self, server: &ServerView, kind: Kind, hour: i64) -> Made {
        let config = self.config();
        let deps = self.deps(&config);
        match create_backup(&deps, server, CreateRequest::new(kind), at(hour))
            .await
            .unwrap()
        {
            Created::Made(made) => *made,
            Created::Skipped { reason } => panic!("skipped: {reason}"),
        }
    }

    async fn restore(
        &self,
        server: &ServerView,
        request: RestoreRequest,
        files: Arc<dyn Files>,
    ) -> Result<RestoreResult, BackupError> {
        let config = self.config();
        let deps = self.deps(&config);
        restore_backup(&deps, files, server, request, at(20)).await
    }

    fn server_dir(&self, server: &ServerView) -> PathBuf {
        self.root
            .join("backups")
            .join(server_dir_name(&server.name))
    }
}

fn real() -> Arc<dyn Files> {
    Arc::new(RealFiles)
}

fn no_request(id: &str) -> RestoreRequest {
    let mut request = RestoreRequest::new(id);
    request.safety = false;
    request
}

fn custom(paths: &[PathBuf], exclude: &[&str]) -> ServerBackupOptions {
    ServerBackupOptions {
        paths: Some(
            paths
                .iter()
                .map(|path| CustomPath {
                    path: path.to_string_lossy().into_owned(),
                    label: None,
                    exclude: exclude.iter().map(|s| (*s).to_string()).collect(),
                })
                .collect(),
        ),
        ..ServerBackupOptions::default()
    }
}

fn server(name: &str) -> ServerView {
    ServerView {
        name: name.into(),
        ..ServerView::default()
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

/// Names under `dir` that a restore may leave behind (`.gp-restore-*`, `.gp-old-*`).
fn leftovers(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".gp-"))
        .collect()
}

/// Every file under `dir` as (relative path, bytes), sorted.
fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(base, &path, out);
            } else {
                let rel = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// A zip with exactly these entries, for an archive this code did not write.
fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut zip = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    for (name, bytes) in entries {
        zip.start_file(*name, options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
}

/// Makes `<id><ext>` in `dest_dir` from a Node-made fixture: the same folders, with each manifest entry's path set to
/// `world_path`. The folders are extracted to `scratch` first.
fn rewrite_fixture(
    fixture: &Path,
    format: Format,
    dest_dir: &Path,
    id: &str,
    world_path: &Path,
    scratch: &Path,
) -> PathBuf {
    let manifest_bytes = read_manifest(fixture).unwrap();
    let mut manifest: Value = serde_json::from_slice(&manifest_bytes).unwrap();
    let mut specs = Vec::new();
    for entry in manifest["entries"].as_array_mut().unwrap() {
        let name = entry["name"].as_str().unwrap().to_string();
        entry["path"] = Value::String(world_path.to_string_lossy().into_owned());
        extract_entry(fixture, &name, scratch).unwrap();
        specs.push(ArchiveSpec {
            leaf: name.clone(),
            path: scratch.join(&name),
            is_dir: entry["type"] == "dir",
            exclude: entry["exclude"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect(),
        });
    }
    let json = serde_json::to_vec(&manifest).unwrap();
    fs::create_dir_all(dest_dir).unwrap();
    let archive = dest_dir.join(format!("{id}{}", format.extension()));
    let partial = dest_dir.join(format!("{id}{}.partial", format.extension()));
    create_archive(&partial, format, Level::Balanced, &json, &specs).unwrap();
    fs::rename(&partial, &archive).unwrap();
    archive
}

#[tokio::test]
async fn node_fixtures_restore_after_their_paths_are_rewritten() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/node-backup");
    // (id, the fixture's file, its archive format): one zip, one tar.zst and one tar.xz, as Node wrote them.
    let cases = [
        (
            "Fixture-Backup_20261118-210023_manual",
            "Fixture-Backup_20261118-210023_manual.zip",
            Format::Zip,
        ),
        (
            "Fixture-Backup_20261118-210023_scheduled",
            "Fixture-Backup_20261118-210023_scheduled.tar.zst",
            Format::Zstd,
        ),
        (
            "Fixture-Backup_20261118-210024_pre-update",
            "Fixture-Backup_20261118-210024_pre-update.tar.xz",
            Format::Xz,
        ),
    ];
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let world = root.join("install").join("World");
    let srv = server("Fixture Server");
    for (id, file, format) in cases {
        let scratch = root.join(format!("scratch-{file}"));
        fs::create_dir_all(&scratch).unwrap();
        let fixture = fixtures.join(file);
        let setup = Setup::new(root, custom(std::slice::from_ref(&world), &[]));
        let server_dir = setup.server_dir(&srv);
        rewrite_fixture(&fixture, format, &server_dir, id, &world, &scratch);
        let expected = tree(&scratch.join("World"));
        assert!(!expected.is_empty());

        let result = setup.restore(&srv, no_request(id), real()).await.unwrap();
        assert_eq!(result.restored, vec![world.to_string_lossy().into_owned()]);
        assert_eq!(tree(&world), expected, "{file}");
        assert!(leftovers(world.parent().unwrap()).is_empty());
    }
}

#[tokio::test]
async fn rust_backup_restores_and_carries_excluded_logs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let saved = root.join("install").join("Saved");
    write(&saved.join("world.sav"), "world v1");
    write(&saved.join("Logs").join("game.log"), "log v1");
    let srv = server("Carry Server");
    let setup = Setup::new(root, custom(std::slice::from_ref(&saved), &["Logs"]));
    let made = setup.back_up(&srv, Kind::Manual, 1).await;

    write(&saved.join("world.sav"), "world v2");
    write(&saved.join("Logs").join("game.log"), "log v2");
    let result = setup
        .restore(&srv, no_request(&made.id), real())
        .await
        .unwrap();

    assert_eq!(result.restored, vec![saved.to_string_lossy().into_owned()]);
    assert_eq!(result.safety_backup, None);
    assert_eq!(read(&saved.join("world.sav")), "world v1");
    // The logs are not in the backup, so the ones that were there are carried over.
    assert_eq!(read(&saved.join("Logs").join("game.log")), "log v2");
    assert!(leftovers(saved.parent().unwrap()).is_empty());
    assert!(setup
        .events
        .kinds()
        .contains(&"backup.restored".to_string()));
}

#[tokio::test]
async fn a_failing_second_target_rolls_the_first_back() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let a = root.join("install").join("A");
    let b = root.join("install").join("B");
    write(&a.join("a.txt"), "a1");
    write(&b.join("b.txt"), "b1");
    let srv = server("Rollback Server");
    let setup = Setup::new(root, custom(&[a.clone(), b.clone()], &[]));
    let made = setup.back_up(&srv, Kind::Manual, 1).await;
    write(&a.join("a.txt"), "a2");
    write(&b.join("b.txt"), "b2");

    let files: Arc<dyn Files> = Arc::new(FailingExtract {
        inner: RealFiles,
        extracts: AtomicUsize::new(0),
        fail_on: 2,
    });
    let err = setup
        .restore(&srv, no_request(&made.id), files)
        .await
        .unwrap_err();

    assert_eq!(err.code, "restore_failed");
    assert_eq!(err.status, 500);
    assert_eq!(read(&a.join("a.txt")), "a2");
    assert_eq!(read(&b.join("b.txt")), "b2");
    assert!(leftovers(&root.join("install")).is_empty());
    assert!(setup
        .events
        .kinds()
        .contains(&"backup.restore_failed".to_string()));
}

#[tokio::test]
async fn a_running_server_is_refused_and_nothing_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let saved = root.join("install").join("Saved");
    write(&saved.join("world.sav"), "world v1");
    let srv = server("Running Server");
    let mut setup = Setup::new(root, custom(std::slice::from_ref(&saved), &[]));
    let made = setup.back_up(&srv, Kind::Manual, 1).await;
    write(&saved.join("world.sav"), "world v2");

    setup.gate = Gate::new(true);
    let err = setup
        .restore(&srv, no_request(&made.id), real())
        .await
        .unwrap_err();

    assert_eq!(err.code, "server_running");
    assert_eq!(err.status, 409);
    assert_eq!(read(&saved.join("world.sav")), "world v2");
    assert!(setup.gate.calls().is_empty());
}

#[tokio::test]
async fn restart_stops_the_server_and_starts_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let saved = root.join("install").join("Saved");
    write(&saved.join("world.sav"), "world v1");
    let srv = server("Restart Server");
    let mut setup = Setup::new(root, custom(std::slice::from_ref(&saved), &[]));
    let made = setup.back_up(&srv, Kind::Manual, 1).await;
    write(&saved.join("world.sav"), "world v2");

    setup.gate = Gate::new(true);
    let mut request = no_request(&made.id);
    request.restart = true;
    let result = setup.restore(&srv, request, real()).await.unwrap();

    assert_eq!(setup.gate.calls(), vec!["stop", "start"]);
    assert!(result.restarted);
    assert_eq!(result.online, Some(true));
    assert_eq!(read(&saved.join("world.sav")), "world v1");
}

#[tokio::test]
async fn shared_folder_is_refused_until_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let valheim = home
        .join("AppData")
        .join("LocalLow")
        .join("IronGate")
        .join("Valheim");
    write(&valheim.join("world.db"), "w1");
    let srv = ServerView {
        name: "Shared Server".into(),
        template_type: Some("valheim".into()),
        ..ServerView::default()
    };
    let mut setup = Setup::new(&home, ServerBackupOptions::default());
    setup.env = Env {
        vars: vec![("USERPROFILE".into(), home.to_string_lossy().into_owned())],
        home: Some(home.clone()),
        ..Env::default()
    };
    let made = setup.back_up(&srv, Kind::Manual, 1).await;
    write(&valheim.join("world.db"), "w2");

    let err = setup
        .restore(&srv, no_request(&made.id), real())
        .await
        .unwrap_err();
    assert_eq!(err.code, "shared_folder");
    assert_eq!(err.status, 409);
    assert_eq!(read(&valheim.join("world.db")), "w2");

    let mut request = no_request(&made.id);
    request.allow_shared = true;
    setup.restore(&srv, request, real()).await.unwrap();
    assert_eq!(read(&valheim.join("world.db")), "w1");
}

#[tokio::test]
async fn a_folder_no_longer_in_the_list_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let first = root.join("install").join("First");
    let second = root.join("install").join("Second");
    write(&first.join("f.txt"), "f1");
    write(&second.join("s.txt"), "s1");
    let srv = server("Changed Server");
    let mut setup = Setup::new(root, custom(std::slice::from_ref(&first), &[]));
    let made = setup.back_up(&srv, Kind::Manual, 1).await;

    setup.options = custom(std::slice::from_ref(&second), &[]);
    let err = setup
        .restore(&srv, no_request(&made.id), real())
        .await
        .unwrap_err();
    assert_eq!(err.code, "paths_changed");
    assert_eq!(err.status, 400);
    assert_eq!(read(&first.join("f.txt")), "f1");
}

#[tokio::test]
async fn an_archive_with_paths_outside_its_folders_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let srv = server("Hostile Server");
    let setup = Setup::new(root, ServerBackupOptions::default());
    let id = "Hostile-Server_20260501-100000_manual";
    let manifest = br#"{"format":1,"id":"x","entries":[{"name":"Saved","path":"C:\\Saved","label":"Saved","type":"dir","exclude":[]}]}"#;
    write_zip(
        &setup.server_dir(&srv).join(format!("{id}.zip")),
        &[
            ("gp-backup.json", manifest),
            ("Saved/world.sav", b"x"),
            ("../evil.txt", b"x"),
        ],
    );
    assert!(
        list_names(&setup.server_dir(&srv).join(format!("{id}.zip")))
            .unwrap()
            .iter()
            .any(|n| n.contains(".."))
    );

    let err = setup
        .restore(&srv, no_request(id), real())
        .await
        .unwrap_err();
    assert_eq!(err.code, "unsafe_archive");
    assert_eq!(err.status, 400);
    assert!(!root.join("evil.txt").exists());
    assert!(!root.join("install").exists());
}

#[tokio::test]
async fn the_safety_backup_is_made_before_the_files_are_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let saved = root.join("install").join("Saved");
    write(&saved.join("world.sav"), "world v1");
    let srv = server("Safety Server");
    let setup = Setup::new(root, custom(std::slice::from_ref(&saved), &[]));
    let made = setup.back_up(&srv, Kind::Manual, 1).await;
    write(&saved.join("world.sav"), "world v2");

    let result = setup
        .restore(&srv, RestoreRequest::new(made.id.clone()), real())
        .await
        .unwrap();

    let safety = result.safety_backup.expect("a safety backup");
    let kinds: Vec<Kind> = list_backups(&setup.server_dir(&srv))
        .into_iter()
        .filter(|b| b.id == safety)
        .map(|b| b.kind)
        .collect();
    assert_eq!(kinds, vec![Kind::PreRestore]);
    assert_eq!(read(&saved.join("world.sav")), "world v1");
}

#[tokio::test]
async fn a_failed_safety_backup_refuses_the_restore() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let saved = root.join("install").join("Saved");
    write(&saved.join("world.sav"), "world v1");
    let srv = server("Refused Server");
    let mut setup = Setup::new(root, custom(std::slice::from_ref(&saved), &[]));
    let made = setup.back_up(&srv, Kind::Manual, 1).await;
    write(&saved.join("world.sav"), "world v2");

    // Less than the panel's minimum free space: the safety backup cannot be made.
    setup.disk = Room(1 << 30);
    setup.min_free_gb = 2.0;
    let err = setup
        .restore(&srv, RestoreRequest::new(made.id.clone()), real())
        .await
        .unwrap_err();

    assert_eq!(err.code, "safety_failed");
    assert_eq!(err.status, 500);
    assert_eq!(read(&saved.join("world.sav")), "world v2");
}

#[tokio::test]
async fn too_little_free_space_is_refused_with_507() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let saved = root.join("install").join("Saved");
    write(&saved.join("world.sav"), "world v1");
    let srv = server("Space Server");
    let mut setup = Setup::new(root, custom(std::slice::from_ref(&saved), &[]));
    let made = setup.back_up(&srv, Kind::Manual, 1).await;
    write(&saved.join("world.sav"), "world v2");

    setup.disk = Room(0);
    let err = setup
        .restore(&srv, no_request(&made.id), real())
        .await
        .unwrap_err();
    assert_eq!(err.code, "low_space");
    assert_eq!(err.status, 507);
    assert_eq!(read(&saved.join("world.sav")), "world v2");
}

#[tokio::test]
async fn a_missing_backup_is_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let srv = server("Missing Server");
    let setup = Setup::new(dir.path(), ServerBackupOptions::default());
    let err = setup
        .restore(
            &srv,
            no_request("Missing-Server_20260501-100000_manual"),
            real(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "not_found");
    assert_eq!(err.status, 404);
}
