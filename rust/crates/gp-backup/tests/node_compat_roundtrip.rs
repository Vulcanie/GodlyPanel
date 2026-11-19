#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A backup made by this code is listed, read and extracted by Windows' `tar.exe` (bsdtar), the tool Node uses; and the
//! backups Node made (the fixtures) are listed here. The `tar.exe` checks are skipped when the tool is not there.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, Utc};
use gp_backup::create::{create_backup, CreateRequest, Created, Deps};
use gp_backup::layout::server_dir_name;
use gp_backup::listing::list_backups;
use gp_backup::ports::{
    BoxFuture, ConfigView, Disk, EventSink, RconSaver, SavePlan, ServerGate, ServerView, Settle,
};
use gp_backup::settings::{PanelBackupConfig, ServerBackupOptions};
use gp_backup::specs::Env;
use gp_backup::types::Kind;
use serde_json::Value;

const TAR_EXE: &str = r"C:\Windows\System32\tar.exe";

struct Gate;
impl ServerGate for Gate {
    fn is_running<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
    fn is_fully_stopped<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
    fn stop_and_wait<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn start_and_wait<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async { Ok(true) })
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

struct Quiet;
impl EventSink for Quiet {
    fn event(
        &self,
        _kind: &str,
        _level: &str,
        _server: &str,
        _message: &str,
        _data: Option<Value>,
    ) {
    }
    fn progress(&self, _server: &str, _phase: &str, _detail: Option<&str>) {}
}

struct Roomy;
impl Disk for Roomy {
    fn free_bytes(&self, _dir: &Path) -> Result<u64, String> {
        Ok(1 << 40)
    }
}

struct NoWait;
impl Settle for NoWait {
    fn settle(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

struct Config {
    root: PathBuf,
    options: ServerBackupOptions,
}
impl ConfigView for Config {
    fn panel(&self) -> PanelBackupConfig {
        PanelBackupConfig {
            root: self.root.clone(),
            min_free_gb: 0.0,
            ..PanelBackupConfig::default()
        }
    }
    fn server_options(&self, _server: &str) -> ServerBackupOptions {
        self.options.clone()
    }
}

fn tar_available() -> bool {
    let present = Path::new(TAR_EXE).exists();
    if !present {
        eprintln!("skipped: {TAR_EXE} is not installed");
    }
    present
}

fn at(hour: i64) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-05-01T08:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
        + chrono::TimeDelta::seconds(3600 * hour)
}

/// A folder with a world file, a settings file and a logs folder the template leaves out.
fn make_install(root: &Path) -> PathBuf {
    let install = root.join("install");
    let saved = install.join("ConanSandbox").join("Saved");
    fs::create_dir_all(saved.join("Logs")).unwrap();
    fs::create_dir_all(saved.join("Config")).unwrap();
    fs::write(saved.join("world.sav"), "world ü bytes").unwrap();
    fs::write(saved.join("Config").join("settings.ini"), "[x]\n").unwrap();
    fs::write(saved.join("Logs").join("game.log"), "log").unwrap();
    install
}

fn server(install: &Path, name: &str) -> ServerView {
    ServerView {
        name: name.into(),
        install_dir: Some(install.to_path_buf()),
        working_dir: Some(install.to_path_buf()),
        template_type: Some("conan".into()),
        ..ServerView::default()
    }
}

async fn make(
    root: &Path,
    server: &ServerView,
    format: &str,
    hour: i64,
) -> gp_backup::create::Made {
    let config = Config {
        root: root.join("backups"),
        options: ServerBackupOptions {
            format: Some(format.into()),
            ..ServerBackupOptions::default()
        },
    };
    let env = Env::default();
    let deps = Deps {
        gate: &Gate,
        rcon: &NoRcon,
        events: &Quiet,
        disk: &Roomy,
        settle: &NoWait,
        config: &config,
        env: &env,
    };
    match create_backup(&deps, server, CreateRequest::new(Kind::Manual), at(hour))
        .await
        .unwrap()
    {
        Created::Made(made) => *made,
        Created::Skipped { reason } => panic!("skipped: {reason}"),
    }
}

fn tar(args: &[&str]) -> (bool, String) {
    let out = Command::new(TAR_EXE)
        .args(args)
        .output()
        .expect("run tar.exe");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[tokio::test]
async fn rust_backups_are_read_and_extracted_by_tar_exe_in_every_format() {
    let root = tempfile::tempdir().unwrap();
    let install = make_install(root.path());
    let srv = server(&install, "Compat");
    for (hour, format) in ["zip", "zstd", "xz"].into_iter().enumerate() {
        let made = make(root.path(), &srv, format, hour as i64).await;
        let folder = root.path().join("backups").join(server_dir_name("Compat"));
        let listed = list_backups(&folder);
        let entry = listed.iter().find(|b| b.id == made.id).expect("listed");
        assert_eq!(entry.format.as_str(), format);
        assert!(entry.has_record);
        if !tar_available() {
            continue;
        }
        let archive = made.archive.to_string_lossy().into_owned();
        let (ok, names) = tar(&["-tf", &archive]);
        assert!(ok, "tar -tf failed for {format}");
        assert!(names.contains("gp-backup.json"), "{names}");
        assert!(names.contains("world.sav"), "{names}");
        assert!(!names.contains("game.log"), "logs are excluded: {names}");

        let out = root.path().join(format!("extract-{format}"));
        fs::create_dir_all(&out).unwrap();
        let out_text = out.to_string_lossy().into_owned();
        let (ok, _) = tar(&["-xf", &archive, "-C", &out_text]);
        assert!(ok, "tar -xf failed for {format}");
        let restored = fs::read_to_string(out.join("Saved").join("world.sav")).unwrap();
        assert_eq!(
            restored, "world ü bytes",
            "{format}: the world is byte-identical"
        );
        let manifest = fs::read_to_string(out.join("gp-backup.json")).unwrap();
        let manifest: Value = serde_json::from_str(&manifest).unwrap();
        assert_eq!(manifest["format"], 1);
        assert_eq!(manifest["archiveFormat"], format);
    }
}

#[test]
fn node_made_backups_are_listed_by_kind_and_format() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/node-backup");
    let folder = tempfile::tempdir().unwrap();
    for entry in fs::read_dir(&fixtures).unwrap().flatten() {
        fs::copy(entry.path(), folder.path().join(entry.file_name())).unwrap();
    }
    let listed = list_backups(folder.path());
    assert_eq!(listed.len(), 3, "{listed:?}");
    let mut seen: Vec<(String, String, bool)> = listed
        .iter()
        .map(|b| {
            (
                b.kind.as_str().to_string(),
                b.format.as_str().to_string(),
                b.has_record,
            )
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        vec![
            ("manual".into(), "zip".into(), true),
            ("pre-update".into(), "xz".into(), true),
            ("scheduled".into(), "zstd".into(), true),
        ]
    );
    assert!(listed.iter().all(|b| b.id.starts_with("Fixture-Backup_")));
    if tar_available() {
        let zip = folder
            .path()
            .join("Fixture-Backup_20261118-210023_manual.zip");
        let (ok, names) = tar(&["-tf", &zip.to_string_lossy()]);
        assert!(ok && names.contains("gp-backup.json"), "{names}");
    }
}
