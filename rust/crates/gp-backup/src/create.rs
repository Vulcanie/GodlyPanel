//! Making a backup: port of `createBackup`. The checks come first and touch nothing (folders, size limit, room, skip);
//! then the server is stopped or saved, the archive is written and read back in `<id>.verify`, renamed into place, recorded, and the
//! retention rules run. Offsite copies are the caller's job: it gets the id back and copies it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use chrono::{DateTime, Local, SecondsFormat, Utc};
use serde_json::{Map, Value};

use crate::archive::{create_archive, verify, ArchiveSpec};
use crate::fingerprint::{fingerprint_of, scan_spec, SpecScan};
use crate::layout::{backup_id, server_dir_name, slug, stamp};
use crate::listing::{list_backups, Backup};
use crate::manage::{apply_retention, remove_files};
use crate::manifest::{
    to_node_json, write_record, Manifest, ManifestEntry, Record, FORMAT_VERSION,
};
use crate::ports::{
    ConfigView, Disk, EventSink, RconSaver, SavePlan, ServerGate, ServerView, Settle,
};
use crate::retention::{plan_make_room, Item, LocalRules};
use crate::settings::{resolve_mode, PanelBackupConfig, ServerBackupOptions};
use crate::specs::{specs_for, Env, Spec};
use crate::types::{BackupError, Format, Kind, Level};

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// What a backup runs against: the server's gate, RCON, events, disk, settle pause, config and environment.
pub struct Deps<'a> {
    pub gate: &'a dyn ServerGate,
    pub rcon: &'a dyn RconSaver,
    pub events: &'a dyn EventSink,
    pub disk: &'a dyn Disk,
    pub settle: &'a dyn Settle,
    pub config: &'a dyn ConfigView,
    pub env: &'a Env,
}

/// One request to back up a server.
pub struct CreateRequest {
    pub kind: Kind,
    pub reason: Option<String>,
    /// `"stop"` or `"live"`; `None` takes the server's own setting, then `auto`.
    pub mode: Option<String>,
    /// For a scheduled run: skip when nothing has changed since the newest backup (when the settings allow it).
    pub skip_if_unchanged: bool,
    /// Called once the checks have passed and the real work begins (the caller marks the operation as running).
    pub on_ready: Option<Box<dyn FnOnce() + Send>>,
}

impl CreateRequest {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            reason: None,
            mode: None,
            skip_if_unchanged: false,
            on_ready: None,
        }
    }
}

/// A finished backup: its id, the archive's path and its record.
#[derive(Debug, Clone)]
pub struct Made {
    pub id: String,
    pub archive: PathBuf,
    pub record: Record,
}

/// What [`create_backup`] did.
#[derive(Debug, Clone)]
pub enum Created {
    Made(Box<Made>),
    Skipped { reason: String },
}

/// Everything decided before the server is touched.
struct Job {
    name: String,
    dir: PathBuf,
    kind: Kind,
    reason: Option<String>,
    now: DateTime<Utc>,
    present: Vec<Spec>,
    source_bytes: u64,
    fingerprint: String,
    was_running: bool,
    chosen: &'static str,
    save: SavePlan,
    options: ServerBackupOptions,
    panel: PanelBackupConfig,
    format: Format,
    level: Level,
    id: String,
    archive: PathBuf,
    /// `<id>.verify`: the scratch folder the archive is written and read back in, until it is renamed into place.
    scratch: PathBuf,
    /// The archive inside `scratch`, under its real name (the reader takes the format from the name).
    staged: PathBuf,
    started: Instant,
}

/// What happened to the server while the backup ran, which the cleanup needs.
#[derive(Default)]
struct Session {
    stopped_by_us: bool,
    saves_paused: bool,
    consistent: bool,
}

fn io_error(err: io::Error) -> BackupError {
    BackupError::new("io_error", 500, err.to_string())
}

fn join_error(err: tokio::task::JoinError) -> BackupError {
    BackupError::new("io_error", 500, err.to_string())
}

fn item_of(backup: &Backup) -> Item {
    Item {
        name: format!("{}{}", backup.id, backup.format.extension()),
        id: backup.id.clone(),
        kind: backup.kind,
        when: backup.created_at.clone(),
        size_bytes: backup.size_bytes,
    }
}

/// The backups in a folder, newest first by their creation time (as Node sorts them).
pub fn newest_first(dir: &Path) -> Vec<Backup> {
    let mut backups = list_backups(dir);
    backups.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    backups
}

fn local_rules(options: &ServerBackupOptions, panel: &PanelBackupConfig) -> LocalRules {
    LocalRules {
        keep_count: options.keep_count.unwrap_or(panel.keep_count),
        keep_days: options.keep_days.unwrap_or(panel.keep_days),
        keep_daily: options.keep_daily.unwrap_or(panel.keep_daily),
        keep_weekly: options.keep_weekly.unwrap_or(panel.keep_weekly),
        keep_monthly: options.keep_monthly.unwrap_or(panel.keep_monthly),
        keep_manual: options.keep_manual.unwrap_or(panel.keep_manual),
    }
}

/// Makes room under the server's size limit for the backup about to be made (`makeRoomUnderLimit`). Refusal is an error
/// and removes nothing; the safety kinds are always made, and the overrun is logged.
async fn make_room(deps: &Deps<'_>, job: &Job, limit: u64) -> Result<(), BackupError> {
    let backups = newest_first(&job.dir);
    let items: Vec<Item> = backups.iter().map(item_of).collect();
    let plan = plan_make_room(&job.name, &items, job.kind, job.source_bytes, limit)?;
    for id in &plan.remove {
        let names = items
            .iter()
            .filter(|item| &item.id == id)
            .map(|item| item.name.clone())
            .collect::<Vec<_>>();
        remove_files(&job.dir, &names);
        deps.events.event(
            "backup.deleted",
            "info",
            &job.name,
            &format!("Deleted backup {id}."),
            None,
        );
        deps.events.event(
            "backup.trimmed",
            "info",
            &job.name,
            &format!("Removed backup {id} to stay within the size limit."),
            None,
        );
    }
    if plan.over_budget {
        deps.events.event(
            "backup.over_budget",
            "warn",
            &job.name,
            &format!(
                "{}'s backups are over its size limit; the {} backup is made anyway.",
                job.name,
                job.kind.as_str()
            ),
            None,
        );
    }
    Ok(())
}

/// Save commands while the server runs: the pause (Minecraft's `save-off`), the save, then a settle.
async fn live_save(deps: &Deps<'_>, job: &Job, session: &mut Session) -> Result<(), String> {
    if let Some((off, _)) = &job.save.pause {
        session.saves_paused = true;
        deps.rcon.send(&job.name, off).await?;
    }
    let Some(save) = job.save.save_command.as_deref() else {
        return Err("the game has no save command".into());
    };
    deps.rcon.send(&job.name, save).await?;
    deps.settle.settle().await;
    Ok(())
}

/// The copy itself: stop or save, write the archive, read it back, rename, record, retention, completion event.
async fn copy_and_record(
    deps: &Deps<'_>,
    job: &Job,
    session: &mut Session,
) -> Result<Made, BackupError> {
    let name = job.name.as_str();
    if job.was_running && job.chosen == "stop" {
        deps.events.progress(name, "stopping", None);
        deps.gate
            .stop_and_wait(name)
            .await
            .map_err(|err| BackupError::new("stop_failed", 500, err))?;
        session.stopped_by_us = true;
    } else if job.was_running {
        if job.save.can_save_on_command() {
            deps.events.progress(name, "saving", None);
            if let Err(err) = live_save(deps, job, session).await {
                session.consistent = false;
                tracing::warn!(server = name, error = %err, "save command failed; backup copied while running");
            }
        } else {
            // Copying a world while the game writes to it can catch it half-written.
            session.consistent = false;
        }
    }

    deps.events.progress(name, "copying", None);
    let manifest = Manifest {
        format: FORMAT_VERSION,
        id: job.id.clone(),
        server: name.to_string(),
        kind: job.kind.as_str().to_string(),
        reason: job.reason.clone(),
        created_at: job.now.to_rfc3339_opts(SecondsFormat::Millis, true),
        mode: if job.was_running {
            job.chosen.to_string()
        } else {
            "offline".into()
        },
        server_was_running: job.was_running,
        consistent: session.consistent,
        source_bytes: job.source_bytes,
        fingerprint: job.fingerprint.clone(),
        archive_format: job.format.as_str().to_string(),
        archive_level: job.level.as_str().to_string(),
        entries: job
            .present
            .iter()
            .map(|s| ManifestEntry {
                name: s.leaf.clone(),
                path: s.path.to_string_lossy().into_owned(),
                label: s.label.clone(),
                kind: if s.is_directory { "dir" } else { "file" }.to_string(),
                exclude: s.exclude.clone(),
            })
            .collect(),
    };
    let manifest_json = to_node_json(&manifest)
        .map_err(|err| BackupError::new("io_error", 500, err.to_string()))?;
    let specs: Vec<ArchiveSpec> = job
        .present
        .iter()
        .map(|s| ArchiveSpec {
            leaf: s.leaf.clone(),
            path: s.path.clone(),
            is_dir: s.is_directory,
            exclude: s.exclude.clone(),
        })
        .collect();
    fs::create_dir_all(&job.scratch).map_err(io_error)?;
    let (staged, format, level) = (job.staged.clone(), job.format, job.level);
    tokio::task::spawn_blocking(move || {
        create_archive(&staged, format, level, manifest_json.as_bytes(), &specs)
    })
    .await
    .map_err(join_error)??;

    // Read back before the backup is visible under its name, as Node does.
    deps.events.progress(name, "verifying", None);
    let staged = job.staged.clone();
    tokio::task::spawn_blocking(move || verify(&staged))
        .await
        .map_err(join_error)??;
    fs::rename(&job.staged, &job.archive).map_err(io_error)?;
    let _ = fs::remove_dir_all(&job.scratch);

    let size = fs::metadata(&job.archive).map_err(io_error)?.len();
    let record = Record {
        manifest,
        size_bytes: size,
        bytes_before: job.source_bytes,
        bytes_after: size,
        duration_ms: u64::try_from(job.started.elapsed().as_millis()).unwrap_or(u64::MAX),
        extra: Map::<String, Value>::new(),
    };
    write_record(&job.dir.join(format!("{}.json", job.id)), &record).map_err(io_error)?;

    // Node logs nothing for these deletions.
    apply_retention(&job.dir, &local_rules(&job.options, &job.panel), job.now);

    let copied = if session.consistent {
        ""
    } else {
        ", copied while running"
    };
    deps.events.event(
        "backup.completed",
        "info",
        name,
        &format!(
            "Backup of {name} finished ({:.1} MB, {}{copied}).",
            size as f64 / (1024.0 * 1024.0),
            job.kind.as_str()
        ),
        Some(serde_json::json!({ "id": job.id, "kind": job.kind.as_str(), "sizeBytes": size })),
    );
    Ok(Made {
        id: job.id.clone(),
        archive: job.archive.clone(),
        record,
    })
}

/// Takes a backup of `server`. The caller holds the server's lock. Returns what was made or skipped.
pub async fn create_backup(
    deps: &Deps<'_>,
    server: &ServerView,
    request: CreateRequest,
    now: DateTime<Utc>,
) -> Result<Created, BackupError> {
    let CreateRequest {
        kind,
        reason,
        mode,
        skip_if_unchanged,
        on_ready,
    } = request;
    let started = Instant::now();
    let name = server.name.as_str();
    let options = deps.config.server_options(name);
    let panel = deps.config.panel();

    let found = specs_for(server, &options, deps.env);
    if found.specs.is_empty() {
        return Err(BackupError::bad(
            "no_paths",
            "No folders are set up to back up for this server. Choose them in the server's backup settings.",
        ));
    }
    let present: Vec<Spec> = found.specs.into_iter().filter(|s| s.exists).collect();
    if present.is_empty() {
        return Err(BackupError::bad(
            "nothing_to_back_up",
            "None of this server's save folders exist yet, so there is nothing to back up. Start the server once so it creates them.",
        ));
    }
    let mut leaves: Vec<String> = Vec::new();
    for spec in &present {
        let lower = spec.leaf.to_lowercase();
        if leaves.contains(&lower) {
            return Err(BackupError::bad(
                "duplicate_names",
                format!(
                    "Two folders are both called \"{}\", which one archive can't hold. Give them different last folder names.",
                    spec.leaf
                ),
            ));
        }
        leaves.push(lower);
    }

    let dir = panel.root.join(server_dir_name(name));
    fs::create_dir_all(&dir).map_err(io_error)?;

    // One walk of the folders serves the room check, the skip check and the record. The server is not touched yet.
    deps.events.progress(name, "checking", None);
    let to_scan = present.clone();
    let scans: Vec<SpecScan> = tokio::task::spawn_blocking(move || {
        to_scan
            .iter()
            .map(|spec| scan_spec(&spec.path, &spec.exclude))
            .collect()
    })
    .await
    .map_err(join_error)?;
    let source_bytes: u64 = scans.iter().map(|scan| scan.bytes).sum();
    let fingerprint = fingerprint_of(&scans);

    // A scheduled run is skipped only when the setting allows it and the newest backup of any kind holds exactly these files.
    let skipping_on = options.skip_unchanged.unwrap_or(panel.skip_unchanged);
    if skip_if_unchanged && kind == Kind::Scheduled && skipping_on {
        let newest = newest_first(&dir).into_iter().next();
        if newest.and_then(|b| b.fingerprint).as_deref() == Some(fingerprint.as_str()) {
            deps.events.event(
                "backup.skipped",
                "info",
                name,
                &format!(
                    "Skipped the scheduled backup of {name}: no changes since the last backup."
                ),
                None,
            );
            deps.events.progress(name, "done", None);
            return Ok(Created::Skipped {
                reason: "no changes since last backup".into(),
            });
        }
    }

    let gib = |bytes: f64| bytes / GIB;
    let minimal_free_gb = panel.min_free_gb;
    let mut job = Job {
        name: name.to_string(),
        dir: dir.clone(),
        kind,
        reason,
        now,
        present,
        source_bytes,
        fingerprint,
        was_running: false,
        chosen: "stop",
        save: SavePlan::default(),
        options: options.clone(),
        panel: panel.clone(),
        format: Format::Zip,
        level: Level::Balanced,
        id: String::new(),
        archive: PathBuf::new(),
        scratch: PathBuf::new(),
        staged: PathBuf::new(),
        started,
    };

    // The size limit comes before the room check and before the server is touched, so a refusal never stops the server.
    if let Some(limit) = options.max_total_bytes {
        make_room(deps, &job, limit).await?;
    }

    // Room first: a backup that fills the drive is worse than none.
    let free = deps
        .disk
        .free_bytes(&dir)
        .map_err(|err| BackupError::new("io_error", 500, err))?;
    if free as f64 - source_bytes as f64 * 1.05 < minimal_free_gb * GIB {
        return Err(BackupError::new(
            "low_space",
            507,
            format!(
                "Not enough room on the backup drive: {:.1} GB free, this backup needs up to {:.1} GB and {} GB must stay free. Free some space or change the backup folder in Settings.",
                gib(free as f64),
                gib(source_bytes as f64),
                minimal_free_gb
            ),
        ));
    }

    if let Some(ready) = on_ready {
        ready();
    }
    job.was_running = deps.gate.is_running(name).await;
    job.save = deps.rcon.save_plan(name).await;
    let chosen = resolve_mode(mode.as_deref(), &options, job.save.can_save_on_command());
    job.chosen = chosen;

    // The format and level are fixed now: a change made while the backup runs applies to the next one. A name that isn't
    // a known one falls back to the safe default instead of failing the backup.
    let wanted_format = options
        .format
        .clone()
        .unwrap_or_else(|| panel.format.clone());
    job.format = Format::parse(&wanted_format).unwrap_or(Format::Zip);
    let wanted_level = options.level.clone().unwrap_or_else(|| panel.level.clone());
    job.level = Level::parse(&wanted_level).unwrap_or(Level::Balanced);

    let local = now.with_timezone(&Local).naive_local();
    job.id = backup_id(&slug(name), &stamp(&local), kind);
    job.archive = dir.join(format!("{}{}", job.id, job.format.extension()));
    job.scratch = dir.join(format!("{}.verify", job.id));
    job.staged = job
        .scratch
        .join(format!("{}{}", job.id, job.format.extension()));

    let mut session = Session {
        consistent: true,
        ..Session::default()
    };
    let outcome = copy_and_record(deps, &job, &mut session).await;

    if let Err(err) = &outcome {
        let _ = fs::remove_dir_all(&job.scratch);
        deps.events.event(
            "backup.failed",
            "error",
            name,
            &format!("Backup of {name} failed: {}", err.message),
            Some(serde_json::json!({ "kind": kind.as_str() })),
        );
    }
    if session.saves_paused {
        if let Some((_, on)) = &job.save.pause {
            if let Err(err) = deps.rcon.send(name, on).await {
                deps.events.event(
                    "backup.failed",
                    "error",
                    name,
                    &format!(
                        "Couldn't switch {name}'s autosave back on after its backup ({err}). Run \"save-on\" in its console."
                    ),
                    None,
                );
            }
        }
    }
    if session.stopped_by_us {
        deps.events.progress(name, "starting", None);
        if let Err(err) = deps.gate.start_and_wait(name).await {
            deps.events.event(
                "server.start_failed",
                "error",
                name,
                &format!("{name} was stopped for its backup and could not be started again: {err}"),
                None,
            );
        }
    }
    deps.events.progress(name, "done", None);
    outcome.map(|made| Created::Made(Box::new(made)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::ports::fakes::{FakeConfig, FakeDisk, FakeEvents, FakeGate, FakeRcon, FakeSettle};
    use crate::ports::PackBackup;
    use crate::settings::CustomPath;

    struct World {
        root: tempfile::TempDir,
        server: ServerView,
    }

    /// A Conan-like install: `ConanSandbox/Saved` with a world file and a logs folder the template leaves out.
    fn world(name: &str) -> World {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("install");
        let saved = install.join("ConanSandbox").join("Saved");
        fs::create_dir_all(saved.join("Logs")).unwrap();
        fs::write(saved.join("world.sav"), b"world bytes").unwrap();
        fs::write(saved.join("Logs").join("game.log"), b"log").unwrap();
        let server = ServerView {
            name: name.into(),
            install_dir: Some(install.clone()),
            working_dir: Some(install),
            start_script: None,
            template_type: Some("conan".into()),
            pack_backup: None::<PackBackup>,
        };
        World { root, server }
    }

    fn config(root: &Path) -> FakeConfig {
        FakeConfig {
            panel: PanelBackupConfig {
                root: root.join("backups"),
                min_free_gb: 0.0,
                ..PanelBackupConfig::default()
            },
            ..FakeConfig::default()
        }
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-03-10T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    struct Rig {
        gate: FakeGate,
        rcon: FakeRcon,
        events: FakeEvents,
        disk: FakeDisk,
        settle: FakeSettle,
        config: FakeConfig,
        env: Env,
    }

    impl Rig {
        fn new(world: &World, running: bool) -> Self {
            Self {
                gate: FakeGate::new(running),
                rcon: FakeRcon::default(),
                events: FakeEvents::default(),
                disk: FakeDisk(500 * 1024 * 1024 * 1024),
                settle: FakeSettle::default(),
                config: config(world.root.path()),
                env: Env::default(),
            }
        }

        fn deps(&self) -> Deps<'_> {
            Deps {
                gate: &self.gate,
                rcon: &self.rcon,
                events: &self.events,
                disk: &self.disk,
                settle: &self.settle,
                config: &self.config,
                env: &self.env,
            }
        }
    }

    async fn run(rig: &Rig, server: &ServerView, kind: Kind) -> Result<Created, BackupError> {
        create_backup(&rig.deps(), server, CreateRequest::new(kind), now()).await
    }

    fn made(created: Created) -> Box<Made> {
        match created {
            Created::Made(made) => made,
            Created::Skipped { reason } => panic!("skipped: {reason}"),
        }
    }

    #[tokio::test]
    async fn stopped_server_gets_a_zip_record_and_restarts() {
        let world = world("Fake Backup");
        let rig = Rig::new(&world, true);
        let made = made(run(&rig, &world.server, Kind::Manual).await.unwrap());
        assert!(made.id.starts_with("Fake-Backup_2026031"), "{}", made.id);
        assert!(made.id.ends_with("_manual"));
        assert!(made.archive.to_string_lossy().ends_with(".zip"));
        assert_eq!(made.record.manifest.mode, "stop");
        assert!(made.record.manifest.consistent);
        assert!(made.record.manifest.server_was_running);
        assert_eq!(made.record.bytes_before, made.record.manifest.source_bytes);
        assert_eq!(
            rig.gate.calls(),
            vec!["stop".to_string(), "start".to_string()]
        );
        let folder = made.archive.parent().unwrap();
        assert!(!fs::read_dir(folder)
            .unwrap()
            .flatten()
            .any(|e| e.path().to_string_lossy().ends_with(".verify")));
        assert!(made.archive.exists());
        let record_file = made
            .archive
            .parent()
            .unwrap()
            .join(format!("{}.json", made.id));
        assert!(record_file.exists());
        assert!(rig.events.kinds().contains(&"backup.completed".to_string()));
        assert_eq!(
            rig.events.phases.lock().unwrap().last().map(String::as_str),
            Some("done")
        );
    }

    #[tokio::test]
    async fn archive_holds_the_manifest_and_the_saved_files_without_logs() {
        let world = world("Exclusions");
        let rig = Rig::new(&world, false);
        let made = made(run(&rig, &world.server, Kind::Manual).await.unwrap());
        let names = crate::archive::list_names(&made.archive).unwrap();
        assert!(names.iter().any(|n| n == "gp-backup.json"));
        assert!(names.iter().any(|n| n == "Saved/world.sav"));
        assert!(!names.iter().any(|n| n.contains("game.log")));
        assert_eq!(made.record.manifest.mode, "offline");
        assert!(rig.gate.calls().is_empty());
    }

    #[tokio::test]
    async fn live_minecraft_save_is_bracketed_and_never_stops_the_server() {
        let world = world("Minecraft");
        let mut rig = Rig::new(&world, true);
        rig.rcon.plan = SavePlan {
            save_command: Some("save-all flush".into()),
            pause: Some(("save-off".into(), "save-on".into())),
            rcon: true,
        };
        let made = made(run(&rig, &world.server, Kind::Manual).await.unwrap());
        assert_eq!(
            *rig.rcon.sent.lock().unwrap(),
            vec![
                "save-off".to_string(),
                "save-all flush".to_string(),
                "save-on".to_string()
            ]
        );
        assert!(rig.gate.calls().is_empty());
        assert_eq!(*rig.settle.0.lock().unwrap(), 1);
        assert!(made.record.manifest.consistent);
        assert_eq!(made.record.manifest.mode, "live");
    }

    #[tokio::test]
    async fn save_on_is_sent_even_when_the_save_fails() {
        let world = world("Minecraft");
        let mut rig = Rig::new(&world, true);
        rig.rcon.plan = SavePlan {
            save_command: Some("save-all flush".into()),
            pause: Some(("save-off".into(), "save-on".into())),
            rcon: true,
        };
        rig.rcon.fail = vec!["save-all flush".into()];
        let made = made(run(&rig, &world.server, Kind::Manual).await.unwrap());
        assert_eq!(
            rig.rcon.sent.lock().unwrap().last().map(String::as_str),
            Some("save-on")
        );
        assert!(!made.record.manifest.consistent);
        assert_eq!(*rig.settle.0.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn live_without_rcon_is_inconsistent_and_keeps_running() {
        let world = world("Live Only");
        let rig = Rig::new(&world, true);
        let mut request = CreateRequest::new(Kind::Manual);
        request.mode = Some("live".into());
        let made = made(
            create_backup(&rig.deps(), &world.server, request, now())
                .await
                .unwrap(),
        );
        assert!(!made.record.manifest.consistent);
        assert_eq!(made.record.manifest.mode, "live");
        assert!(rig.gate.calls().is_empty());
    }

    #[tokio::test]
    async fn stop_mode_restarts_the_server_even_if_it_does_not_answer() {
        let world = world("Stops");
        let rig = Rig::new(&world, true);
        *rig.gate.start_answers.lock().unwrap() = false;
        let made = made(run(&rig, &world.server, Kind::Manual).await.unwrap());
        assert_eq!(
            rig.gate.calls(),
            vec!["stop".to_string(), "start".to_string()]
        );
        assert!(made.archive.exists());
    }

    #[tokio::test]
    async fn stop_failure_is_reported_and_nothing_is_written() {
        let world = world("Stuck");
        let rig = Rig::new(&world, true);
        *rig.gate.fail_stop.lock().unwrap() = true;
        let err = run(&rig, &world.server, Kind::Manual).await.unwrap_err();
        assert_eq!(err.code, "stop_failed");
        assert_eq!(rig.events.messages("backup.failed").len(), 1);
        let dir = world
            .root
            .path()
            .join("backups")
            .join(server_dir_name("Stuck"));
        let files: Vec<_> = fs::read_dir(&dir).unwrap().flatten().collect();
        assert!(files.is_empty(), "no archive or record left");
    }

    #[tokio::test]
    async fn scheduled_run_is_skipped_when_nothing_changed() {
        let world = world("Fake Backup");
        let rig = Rig::new(&world, false);
        run(&rig, &world.server, Kind::Manual).await.unwrap();
        let mut request = CreateRequest::new(Kind::Scheduled);
        request.skip_if_unchanged = true;
        match create_backup(&rig.deps(), &world.server, request, now())
            .await
            .unwrap()
        {
            Created::Skipped { reason } => assert_eq!(reason, "no changes since last backup"),
            Created::Made(_) => panic!("should skip"),
        }
        assert_eq!(
            rig.events.messages("backup.skipped"),
            vec![
                "Skipped the scheduled backup of Fake Backup: no changes since the last backup."
                    .to_string()
            ]
        );
        let dir = world
            .root
            .path()
            .join("backups")
            .join(server_dir_name("Fake Backup"));
        assert_eq!(list_backups(&dir).len(), 1);
    }

    #[tokio::test]
    async fn changed_world_or_manual_run_is_not_skipped() {
        let world = world("Changed");
        let rig = Rig::new(&world, false);
        run(&rig, &world.server, Kind::Manual).await.unwrap();
        let mut request = CreateRequest::new(Kind::Manual);
        request.skip_if_unchanged = true;
        assert!(matches!(
            create_backup(&rig.deps(), &world.server, request, now())
                .await
                .unwrap(),
            Created::Made(_)
        ));
        let mut scheduled = CreateRequest::new(Kind::Scheduled);
        scheduled.skip_if_unchanged = true;
        assert!(matches!(
            create_backup(&rig.deps(), &world.server, scheduled, now())
                .await
                .unwrap(),
            Created::Skipped { .. }
        ));
    }

    #[tokio::test]
    async fn skip_setting_off_backs_up_anyway() {
        let world = world("Off");
        let mut rig = Rig::new(&world, false);
        rig.config.servers.insert(
            "Off".into(),
            ServerBackupOptions {
                skip_unchanged: Some(false),
                ..ServerBackupOptions::default()
            },
        );
        run(&rig, &world.server, Kind::Manual).await.unwrap();
        let mut request = CreateRequest::new(Kind::Scheduled);
        request.skip_if_unchanged = true;
        assert!(matches!(
            create_backup(&rig.deps(), &world.server, request, now())
                .await
                .unwrap(),
            Created::Made(_)
        ));
    }

    #[tokio::test]
    async fn low_space_is_refused_before_the_server_is_touched() {
        let world = world("Tight");
        let mut rig = Rig::new(&world, true);
        rig.config.panel.min_free_gb = 1.0e9;
        let err = run(&rig, &world.server, Kind::Manual).await.unwrap_err();
        assert_eq!(err.code, "low_space");
        assert_eq!(err.status, 507);
        assert!(rig.gate.calls().is_empty());
    }

    #[tokio::test]
    async fn no_folders_and_no_files_are_refused() {
        let world = world("Nothing");
        let mut rig = Rig::new(&world, false);
        let mut none = world.server.clone();
        none.template_type = None;
        assert_eq!(
            run(&rig, &none, Kind::Manual).await.unwrap_err().code,
            "no_paths"
        );

        let mut missing = world.server.clone();
        missing.template_type = None;
        rig.config.servers.insert(
            missing.name.clone(),
            ServerBackupOptions {
                paths: Some(vec![CustomPath {
                    path: world
                        .root
                        .path()
                        .join("absent")
                        .to_string_lossy()
                        .into_owned(),
                    label: None,
                    exclude: vec![],
                }]),
                ..ServerBackupOptions::default()
            },
        );
        assert_eq!(
            run(&rig, &missing, Kind::Manual).await.unwrap_err().code,
            "nothing_to_back_up"
        );
    }

    #[tokio::test]
    async fn size_limit_trims_the_oldest_scheduled_backup_first() {
        let world = world("Budget");
        let mut rig = Rig::new(&world, false);
        let first = made(
            create_backup(
                &rig.deps(),
                &world.server,
                CreateRequest::new(Kind::Scheduled),
                at(0),
            )
            .await
            .unwrap(),
        );
        let second = made(
            create_backup(
                &rig.deps(),
                &world.server,
                CreateRequest::new(Kind::Scheduled),
                at(1),
            )
            .await
            .unwrap(),
        );
        let size = first.record.size_bytes.max(second.record.size_bytes);
        rig.config.servers.insert(
            "Budget".into(),
            ServerBackupOptions {
                max_total_bytes: Some(size * 2),
                ..ServerBackupOptions::default()
            },
        );
        let third = made(run(&rig, &world.server, Kind::Manual).await.unwrap());
        assert_eq!(
            rig.events
                .kinds()
                .iter()
                .filter(|k| *k == "backup.trimmed")
                .count(),
            1
        );
        let dir = world
            .root
            .path()
            .join("backups")
            .join(server_dir_name("Budget"));
        let ids: Vec<String> = list_backups(&dir).into_iter().map(|b| b.id).collect();
        assert!(!ids.contains(&first.id), "the oldest scheduled backup goes");
        assert!(ids.contains(&second.id) && ids.contains(&third.id));
    }

    #[tokio::test]
    async fn over_limit_manual_backup_is_refused_and_removes_nothing() {
        let world = world("Full");
        let mut rig = Rig::new(&world, false);
        let manual = made(run(&rig, &world.server, Kind::Manual).await.unwrap());
        rig.config.servers.insert(
            "Full".into(),
            ServerBackupOptions {
                max_total_bytes: Some(1),
                ..ServerBackupOptions::default()
            },
        );
        let err = run(&rig, &world.server, Kind::Manual).await.unwrap_err();
        assert_eq!(err.code, "over_budget");
        assert_eq!(err.status, 409);
        let dir = world
            .root
            .path()
            .join("backups")
            .join(server_dir_name("Full"));
        assert_eq!(
            list_backups(&dir).len(),
            1,
            "the earlier manual backup is kept"
        );
        assert!(manual.archive.exists());
    }

    #[tokio::test]
    async fn retention_keeps_the_configured_count_after_each_backup() {
        let world = world("Keeps");
        let mut rig = Rig::new(&world, false);
        rig.config.panel.keep_count = 2;
        for hour in 0..3 {
            let created = create_backup(
                &rig.deps(),
                &world.server,
                CreateRequest::new(Kind::Scheduled),
                at(hour),
            )
            .await;
            assert!(created.is_ok());
        }
        let dir = world
            .root
            .path()
            .join("backups")
            .join(server_dir_name("Keeps"));
        let scheduled = list_backups(&dir)
            .into_iter()
            .filter(|b| b.kind == Kind::Scheduled)
            .count();
        assert_eq!(scheduled, 2);
    }

    /// A time `hour` hours after [`now`], so backups made in one test get different ids (the id has a one-second stamp).
    fn at(hour: i64) -> DateTime<Utc> {
        now() + chrono::TimeDelta::seconds(3600 * hour)
    }

    #[tokio::test]
    async fn on_ready_runs_once_checks_pass() {
        let world = world("Ready");
        let rig = Rig::new(&world, false);
        let flag = std::sync::Arc::new(std::sync::Mutex::new(false));
        let seen = flag.clone();
        let mut request = CreateRequest::new(Kind::Manual);
        request.on_ready = Some(Box::new(move || {
            if let Ok(mut f) = seen.lock() {
                *f = true;
            }
        }));
        create_backup(&rig.deps(), &world.server, request, now())
            .await
            .unwrap();
        assert!(*flag.lock().unwrap());
    }
}
