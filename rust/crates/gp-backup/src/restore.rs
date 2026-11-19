//! Putting a backup back: port of `restoreBackup`. Every check runs before the server is touched. Then the server is
//! stopped (when this call stops it), the current files are backed up (`pre-restore`), each folder is extracted to a
//! scratch folder and swapped in, and the old folder is kept until the whole restore has worked. Any failure undoes
//! the swaps in reverse. Free space is checked on each target's drive (ADR-014 fix).

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;

use crate::archive::{extract_entry, list_names, read_manifest, top_level_sizes, unsafe_entries};
use crate::create::{create_backup, CreateRequest, Created, Deps};
use crate::layout::{archive_path, server_dir_name};
use crate::ports::ServerView;
use crate::specs::{normalize, protected_reason, specs_for};
use crate::types::{BackupError, Kind};

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// The file operations a restore makes. The real one is [`RealFiles`]; tests wrap it to make a step fail.
pub trait Files: Send + Sync {
    fn exists(&self, path: &Path) -> bool;
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    /// Extracts the one top-level entry `leaf` of `archive` into `dest`.
    fn extract(&self, archive: &Path, leaf: &str, dest: &Path) -> Result<(), BackupError>;
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Removes a file or a folder tree. A path that is not there is not an error.
    fn remove_all(&self, path: &Path) -> io::Result<()>;
}

/// The real file operations.
pub struct RealFiles;

impl Files for RealFiles {
    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        fs::create_dir_all(path)
    }

    fn extract(&self, archive: &Path, leaf: &str, dest: &Path) -> Result<(), BackupError> {
        extract_entry(archive, leaf, dest).map(|_| ())
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn remove_all(&self, path: &Path) -> io::Result<()> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
            Ok(_) => fs::remove_file(path),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
}

/// One restore request.
pub struct RestoreRequest {
    pub id: String,
    /// Back up what is about to be replaced first (`safety` in Node). Default true.
    pub safety: bool,
    /// Restore into a folder that other servers share (`allowShared` in Node). Default false.
    pub allow_shared: bool,
    /// Stop a running server first and start it again afterwards. Default false.
    pub restart: bool,
    /// Called once the checks have passed and the server is about to be touched.
    pub on_ready: Option<Box<dyn FnOnce() + Send>>,
}

impl RestoreRequest {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            safety: true,
            allow_shared: false,
            restart: false,
            on_ready: None,
        }
    }
}

/// What a restore did. `online` is `None` when no restart was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreResult {
    pub restored: Vec<String>,
    pub safety_backup: Option<String>,
    pub restarted: bool,
    pub online: Option<bool>,
}

/// The manifest keys a restore reads. Missing keys are tolerated, as Node does.
#[derive(Deserialize)]
struct ManifestIn {
    #[serde(default)]
    entries: Vec<EntryIn>,
}

#[derive(Deserialize)]
struct EntryIn {
    #[serde(default)]
    name: String,
    #[serde(default)]
    path: String,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    exclude: Vec<String>,
}

/// One folder of the backup that will be put back.
#[derive(Debug, Clone)]
struct Target {
    /// The top-level name inside the archive.
    name: String,
    dir: bool,
    exclude: Vec<String>,
    /// The server's own folder the backup goes back to.
    path: PathBuf,
}

/// What is done once the checks have passed.
struct Plan<'a> {
    server: &'a ServerView,
    id: &'a str,
    archive: &'a Path,
    targets: &'a [Target],
    safety: bool,
    was_running: bool,
}

/// A target folder put in place: where it is, and the old folder moved aside (when there was one).
#[derive(Debug, Clone)]
struct Step {
    target: PathBuf,
    old: Option<PathBuf>,
}

fn no_manifest() -> BackupError {
    BackupError::bad(
        "no_manifest",
        "That backup has no readable record of what it holds, so it can't be restored safely.",
    )
}

/// Compares paths the way Windows does: resolved and lower-cased.
fn key_of(path: &Path) -> String {
    normalize(path).to_string_lossy().to_lowercase()
}

/// The drive (or first path part) a folder is on, for the free-space check.
fn drive_of(path: &Path) -> String {
    path.components()
        .next()
        .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// One plain file or folder name, not a path (Node's `SAFE_NAME`).
fn safe_name(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(|c| "\\/:*?\"<>|".contains(c))
}

/// Puts back the backup `request.id` of `server`. The caller holds the server's lock.
pub async fn restore_backup(
    deps: &Deps<'_>,
    files: Arc<dyn Files>,
    server: &ServerView,
    request: RestoreRequest,
    now: DateTime<Utc>,
) -> Result<RestoreResult, BackupError> {
    let RestoreRequest {
        id,
        safety,
        allow_shared,
        restart,
        mut on_ready,
    } = request;
    let name = server.name.as_str();
    let dir = deps.config.panel().root.join(server_dir_name(name));
    let archive = archive_path(&dir, &id)?
        .ok_or_else(|| BackupError::new("not_found", 404, "That backup doesn't exist."))?;

    let was_running = deps.gate.is_running(name).await;
    if was_running && !restart {
        return Err(BackupError::new(
            "server_running",
            409,
            "Stop the server first. Restoring replaces files the game is using. (\"Restart and use this backup\" stops it for you.)",
        ));
    }
    if !was_running && !deps.gate.is_fully_stopped(name).await {
        return Err(BackupError::new(
            "server_running",
            409,
            "The server is still shutting down. Give it a moment, then try again.",
        ));
    }

    deps.events.progress(name, "checking", None);
    let names = list_names(&archive).map_err(|err| {
        BackupError::bad(
            "unreadable",
            format!(
                "That backup can't be read ({}), so nothing was changed. It may be damaged.",
                err.message
            ),
        )
    })?;
    if let Some(first) = unsafe_entries(&names).first() {
        return Err(BackupError::bad(
            "unsafe_archive",
            format!(
                "That archive contains paths outside its folders ({first}), so it won't be restored."
            ),
        ));
    }
    let manifest_bytes = read_manifest(&archive)?;
    let manifest: ManifestIn =
        serde_json::from_slice(&manifest_bytes).map_err(|_| no_manifest())?;

    // The backup can only go back where this server's folders are now.
    let options = deps.config.server_options(name);
    let specs = specs_for(server, &options, deps.env).specs;
    let mut targets: Vec<Target> = Vec::new();
    for entry in &manifest.entries {
        let in_archive = names
            .iter()
            .any(|n| *n == entry.name || n.starts_with(&format!("{}/", entry.name)));
        if !in_archive {
            continue;
        }
        let wanted = key_of(Path::new(&entry.path));
        let found = specs.iter().find(|spec| key_of(&spec.path) == wanted);
        if let Some(spec) = found.filter(|spec| spec.shared) {
            if !allow_shared {
                return Err(BackupError::new(
                    "shared_folder",
                    409,
                    format!(
                        "{} is a folder every such server on this PC shares, and it may hold other servers' worlds, so the restore would replace theirs as well. If you are sure, restore with the go-ahead for shared folders.",
                        spec.path.display()
                    ),
                ));
            }
        }
        let Some(spec) = found else {
            return Err(BackupError::bad(
                "paths_changed",
                format!(
                    "This backup holds {}, which is no longer one of this server's backup folders, so it won't be restored over anything. Add that folder back in the backup settings, or restore it by hand.",
                    entry.path
                ),
            ));
        };
        let shown = spec.path.to_string_lossy().into_owned();
        if let Some(reason) = protected_reason(&shown, deps.env) {
            return Err(BackupError::bad(
                "protected",
                format!("{shown} can't be replaced. {reason}"),
            ));
        }
        targets.push(Target {
            name: entry.name.clone(),
            dir: entry.kind == "dir",
            exclude: entry.exclude.clone(),
            path: spec.path.clone(),
        });
    }
    if targets.is_empty() {
        return Err(BackupError::bad(
            "nothing_to_restore",
            "That backup holds nothing that can be restored to this server.",
        ));
    }

    // Needed bytes are summed per drive, so each drive is checked against what lands on it.
    let sizes: HashMap<String, u64> = top_level_sizes(&archive)?.into_iter().collect();
    let mut per_drive: Vec<(String, PathBuf, u64)> = Vec::new();
    for target in &targets {
        let key = drive_of(&target.path);
        let bytes = sizes.get(&target.name).copied().unwrap_or(0);
        match per_drive.iter_mut().find(|(drive, _, _)| *drive == key) {
            Some(slot) => slot.2 = slot.2.saturating_add(bytes),
            None => {
                let parent = target
                    .path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                per_drive.push((key, parent, bytes));
            }
        }
    }
    for (_, parent, bytes) in &per_drive {
        let needed = *bytes as f64 * 1.1;
        let free = deps
            .disk
            .free_bytes(parent)
            .map_err(|err| BackupError::new("io_error", 500, err))?;
        if (free as f64) < needed {
            return Err(BackupError::new(
                "low_space",
                507,
                format!(
                    "Not enough free space to restore: about {:.1} GB needed.",
                    needed / GIB
                ),
            ));
        }
    }

    if let Some(ready) = on_ready.take() {
        ready();
    }
    let plan = Plan {
        server,
        id: &id,
        archive: &archive,
        targets: &targets,
        safety,
        was_running,
    };
    let mut stopped_by_us = false;
    let replaced = replace(deps, &files, &plan, now, &mut stopped_by_us).await;
    // A server the restore stopped goes back up whatever happened; one that was already stopped is started below only
    // when the restore worked and a restart was asked for.
    if stopped_by_us && replaced.is_err() {
        bring_back_up(
            deps,
            name,
            &format!("{name} was stopped for a restore that didn't go ahead"),
        )
        .await;
    }
    let safety_backup = replaced?;

    let online = if restart {
        Some(
            bring_back_up(
                deps,
                name,
                &format!("{name} was restored but could not be started again"),
            )
            .await,
        )
    } else {
        None
    };
    let message = match (restart, online) {
        (false, _) => format!("Restored {name} from backup {id}."),
        (true, Some(true)) => format!("Restored {name} from backup {id} and started it again."),
        (true, _) => format!("Restored {name} from backup {id}, but it has not come back online."),
    };
    deps.events.event(
        "backup.restored",
        "info",
        name,
        &message,
        Some(json!({
            "id": id,
            "safetyBackup": safety_backup,
            "restarted": restart,
            "online": online,
        })),
    );
    deps.events.progress(name, "done", None);
    Ok(RestoreResult {
        restored: targets
            .iter()
            .map(|t| t.path.to_string_lossy().into_owned())
            .collect(),
        safety_backup,
        restarted: restart,
        online,
    })
}

/// Stops the server when needed, takes the safety backup, and swaps the folders in. Returns the safety backup's id.
/// `stopped` is set once this call has stopped the server, so the caller knows to start it again on failure.
async fn replace(
    deps: &Deps<'_>,
    files: &Arc<dyn Files>,
    plan: &Plan<'_>,
    now: DateTime<Utc>,
    stopped: &mut bool,
) -> Result<Option<String>, BackupError> {
    let name = plan.server.name.as_str();
    if plan.was_running {
        deps.events.progress(name, "stopping", None);
        if let Err(message) = deps.gate.stop_and_wait(name).await {
            return Err(BackupError::new(
                "stop_failed",
                500,
                format!("{message} Nothing was changed."),
            ));
        }
        *stopped = true;
    }

    let mut safety_id = None;
    if plan.safety {
        deps.events.progress(name, "safety-backup", None);
        let request = CreateRequest {
            reason: Some(format!("Before restoring {}", plan.id)),
            mode: Some("live".into()),
            ..CreateRequest::new(Kind::PreRestore)
        };
        match create_backup(deps, plan.server, request, now).await {
            Ok(Created::Made(made)) => safety_id = Some(made.id),
            Ok(Created::Skipped { .. }) => {}
            Err(err) if matches!(err.code, "nothing_to_back_up" | "no_paths") => {}
            Err(err) => {
                return Err(BackupError::new(
                    "safety_failed",
                    500,
                    format!(
                        "Couldn't take the safety backup first ({}), so nothing was changed.",
                        err.message
                    ),
                ));
            }
        }
    }

    deps.events.progress(name, "restoring", None);
    let at = now.timestamp_millis();
    let work_files = Arc::clone(files);
    let archive = plan.archive.to_path_buf();
    let targets = plan.targets.to_vec();
    let applied =
        tokio::task::spawn_blocking(move || apply(work_files.as_ref(), &archive, &targets, at))
            .await
            .map_err(|err| BackupError::new("io_error", 500, err.to_string()))?;
    if let Err(message) = applied {
        let tail = if *stopped {
            " Starting the server again on its old files."
        } else {
            ""
        };
        deps.events.event(
            "backup.restore_failed",
            "error",
            name,
            &format!("Restoring {} to {name} failed: {message}{tail}", plan.id),
            None,
        );
        return Err(BackupError::new(
            "restore_failed",
            500,
            format!(
                "Restore failed and was rolled back: {message}. Something may still be using those files.{}",
                if *stopped {
                    " The server is being started again on its old files."
                } else {
                    ""
                }
            ),
        ));
    }
    Ok(safety_id)
}

/// Swaps every target in. On failure the swaps done so far are undone in reverse. On success the excluded names
/// (logs, crash dumps) are carried over from each old folder, and the scratch and old folders are removed. The error
/// is the message of the failed step.
fn apply(files: &dyn Files, archive: &Path, targets: &[Target], at: i64) -> Result<(), String> {
    let mut done: Vec<Step> = Vec::new();
    let mut cleanup: Vec<PathBuf> = Vec::new();
    if let Err(message) = swap_all(files, archive, targets, at, &mut done, &mut cleanup) {
        for step in done.iter().rev() {
            let _ = files.remove_all(&step.target);
            if let Some(old) = &step.old {
                let _ = files.rename(old, &step.target);
            }
        }
        remove_each(files, &cleanup);
        return Err(message);
    }

    // What a backup leaves out (logs, crash dumps) is not in it, so the replaced folder would lose it. Patterns
    // (Distant Horizons data) are not carried: that data belongs to the world just replaced.
    for target in targets {
        let Some(old) = done
            .iter()
            .find(|step| step.target == target.path)
            .and_then(|step| step.old.clone())
        else {
            continue;
        };
        if !target.dir {
            continue;
        }
        for name in &target.exclude {
            if name.chars().any(|c| c == '*' || c == '?') || !safe_name(name) {
                continue;
            }
            let from = old.join(name);
            let to = target.path.join(name);
            if files.exists(&from) && !files.exists(&to) {
                let _ = files.rename(&from, &to);
            }
        }
    }
    remove_each(files, &cleanup);
    Ok(())
}

fn swap_all(
    files: &dyn Files,
    archive: &Path,
    targets: &[Target],
    at: i64,
    done: &mut Vec<Step>,
    cleanup: &mut Vec<PathBuf>,
) -> Result<(), String> {
    for target in targets {
        let Some(parent) = target.path.parent() else {
            return Err(format!("{} has no parent folder.", target.path.display()));
        };
        files
            .create_dir_all(parent)
            .map_err(|err| err.to_string())?;
        let staging = parent.join(format!(".gp-restore-{at}"));
        files
            .create_dir_all(&staging)
            .map_err(|err| err.to_string())?;
        cleanup.push(staging.clone());
        files
            .extract(archive, &target.name, &staging)
            .map_err(|err| err.message)?;
        let staged = staging.join(&target.name);
        if !files.exists(&staged) {
            return Err(format!("{} was not found in the archive.", target.name));
        }

        let old = parent.join(format!(".gp-old-{at}-{}", target.name));
        let had_old = files.exists(&target.path);
        if had_old {
            files
                .rename(&target.path, &old)
                .map_err(|err| err.to_string())?;
        }
        if let Err(err) = files.rename(&staged, &target.path) {
            if had_old {
                let _ = files.rename(&old, &target.path);
            }
            return Err(err.to_string());
        }
        done.push(Step {
            target: target.path.clone(),
            old: had_old.then(|| old.clone()),
        });
        if had_old {
            cleanup.push(old);
        }
    }
    Ok(())
}

fn remove_each(files: &dyn Files, paths: &[PathBuf]) {
    for path in paths {
        let _ = files.remove_all(path);
    }
}

/// Starts the server and waits for it to answer. A failure is written to the activity feed. Resolves to whether it
/// answered.
async fn bring_back_up(deps: &Deps<'_>, name: &str, problem: &str) -> bool {
    deps.events.progress(name, "starting", None);
    match deps.gate.start_and_wait(name).await {
        Ok(true) => true,
        Ok(false) => {
            deps.events.event(
                "backup.restart_failed",
                "error",
                name,
                &format!(
                    "{problem}: it didn't answer within the time allowed. Look at its Logs tab."
                ),
                None,
            );
            false
        }
        Err(message) => {
            deps.events.event(
                "backup.restart_failed",
                "error",
                name,
                &format!("{problem}: {message}"),
                None,
            );
            false
        }
    }
}
