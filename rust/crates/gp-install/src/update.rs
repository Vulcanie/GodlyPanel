//! The game update flow, its safety checks and the update history. Port of Node's `services/updateService.js`,
//! `updateSafety.js`, `updateHistory.js`, and the remote check of `buildTracker.js`. The automatic rollout that calls this
//! lives in [`crate::auto_update`].
//!
//! Differences from Node, on purpose (ADR-013):
//! - The server lock is taken with `try_acquire` for every server in the update group, so a manual update and an
//!   automatic one can never overlap. A busy server is refused at once (409 `server_busy`).
//! - A SteamCMD run is confirmed by its closing `Success!` line and exit code 0, and a first-run "Missing configuration" is
//!   run again (the shared verdict in [`crate::steamcmd`]). Node trusts the exit code alone.
//! - Every SteamCMD run has a timeout and can be cancelled.
//! - A failed run rolls back: the pre-update save backup is restored when one was taken, the build record is left as it
//!   was (it only moves on success), and the servers that were running are started again.
//! - On success the new build is recorded as seen, so a later build check does not announce the same build again.
//!
//! The history file keeps Node's shape: `data/state/updates-history.json`, keyed by server name, newest 20 records, each
//! `{ at, fromBuild, toBuild, branch, backupId, outcome, rolledBackAt? }`, written with tabs and a trailing newline.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, Utc};
use gp_process::activity::{Activity, ActivityEvent, Level};
use gp_process::control::Engine;
use gp_process::entry::ServerEntry;
use gp_process::ops::{BusyError, OpGuard, Ops};
use gp_store::atomic::{read_json, write_json_atomic};
use serde_json::{json, Map, Value};
use tokio::task::JoinHandle;

use crate::build_tracker::{self, installed_build, AppInfoSource, BoxFuture, BuildError};
use crate::servers_store::ServerStore;
use crate::steamcmd::{self, AppJob, CancelToken, JobKind, JobOptions, RunOptions, SteamError};

/// Records kept per server (Node's `KEEP`).
pub const KEEP_RECORDS: usize = 20;
/// The app info dump can be large; this is far above any real one.
const APP_INFO_TRANSCRIPT_LIMIT: usize = 16 * 1024 * 1024;

// ---- trait seams --------------------------------------------------------------------------------------------------

/// Process control for one server: the real one is [`EngineControl`], tests use a fake.
pub trait ServerControl: Send + Sync {
    /// Whether the server's own program is running.
    fn is_running<'a>(&'a self, name: &'a str) -> BoxFuture<'a, bool>;
    /// Stops the server (its own stop path, with the process engine's grace periods).
    fn stop<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>>;
    /// Starts the server.
    fn start<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>>;
}

/// What the pre-update backup did for one server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupOutcome {
    /// A backup was taken; the id is the backup's.
    Taken(String),
    /// Nothing to back up (no folders set up, or none on disk yet). The update goes on.
    Skipped(String),
    /// The backup failed. Unless the caller said to go on, the update is not run.
    Failed(String),
}

/// The save backups the update uses. The real one calls Node's backup service over loopback in a later wave.
pub trait BackupClient: Send + Sync {
    /// A `pre-update` backup of the server, taken while it is stopped.
    fn pre_update<'a>(&'a self, name: &'a str) -> BoxFuture<'a, BackupOutcome>;
    /// Puts the server's saves back from a backup. The server is stopped.
    fn restore<'a>(
        &'a self,
        name: &'a str,
        backup_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// The real [`ServerControl`]: the process engine's start and stop, and its ownership check for "running".
pub struct EngineControl {
    engine: Arc<Engine>,
}

impl EngineControl {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self { engine }
    }
}

fn entry_of(engine: &Engine, name: &str) -> Result<ServerEntry, String> {
    engine
        .servers
        .get(name)
        .ok_or_else(|| format!("{name} is not in servers.json"))
}

impl ServerControl for EngineControl {
    fn is_running<'a>(&'a self, name: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let Some(entry) = self.engine.servers.get(name) else {
                return false;
            };
            // The recorded process id counts too: a program whose path cannot be read for a moment looks like someone
            // else's, and a wrong "not running" would skip the stop.
            self.engine.find_processes(&entry).await.owned_running()
                || self.engine.pids.live_pid(name).is_some()
        })
    }

    fn stop<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let entry = entry_of(&self.engine, name)?;
            let outcome = self.engine.stop(&entry).await.map_err(|e| e.message)?;
            if outcome.success {
                Ok(())
            } else {
                Err(outcome.message)
            }
        })
    }

    fn start<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let entry = entry_of(&self.engine, name)?;
            let outcome = self.engine.start(&entry).await.map_err(|e| e.message)?;
            if outcome.success {
                Ok(())
            } else {
                Err(outcome.message)
            }
        })
    }
}

/// The real [`AppInfoSource`] for the update check. Runs SteamCMD with the `app_info_print` arguments, with a timeout, and
/// runs it again (up to `max_attempts`) when SteamCMD asks for its first-run setup ("Missing configuration").
pub struct SteamAppInfo {
    pub timeout: Duration,
    pub max_attempts: u32,
}

impl Default for SteamAppInfo {
    fn default() -> Self {
        Self {
            timeout: build_tracker::QUERY_TIMEOUT,
            max_attempts: steamcmd::MAX_ATTEMPTS,
        }
    }
}

impl AppInfoSource for SteamAppInfo {
    fn app_info(&self, exe: &Path, app_id: u32) -> BoxFuture<'_, Result<String, BuildError>> {
        let exe = exe.to_path_buf();
        let timeout = self.timeout;
        let max_attempts = self.max_attempts.max(1);
        Box::pin(async move {
            let args = steamcmd::app_info_args(app_id);
            let mut attempt: u32 = 1;
            loop {
                let mut options = RunOptions::new(timeout);
                options.transcript_limit = APP_INFO_TRANSCRIPT_LIMIT;
                let output = steamcmd::run(&exe, &args, &mut options)
                    .await
                    .map_err(BuildError::Steam)?;
                if output
                    .transcript
                    .to_ascii_lowercase()
                    .contains("missing configuration")
                {
                    if attempt < max_attempts {
                        attempt += 1;
                        continue;
                    }
                    return Err(BuildError::Steam(SteamError::Failed {
                        message: format!(
                            "SteamCMD still reports a setup problem after {max_attempts} runs."
                        ),
                    }));
                }
                return match output.exit_code {
                    Some(0) => Ok(output.transcript),
                    code => Err(BuildError::Exited(code)),
                };
            }
        })
    }
}

// ---- configuration and options ------------------------------------------------------------------------------------

/// The waits and limits the flow uses. Defaults are Node's, except that SteamCMD runs have a timeout.
#[derive(Debug, Clone)]
pub struct Tuning {
    /// Limit for one SteamCMD update run (Node: none).
    pub steam_timeout: Duration,
    /// How long the servers have to stop before the update is abandoned (Node: 90 s).
    pub stop_timeout: Duration,
    pub stop_poll: Duration,
    /// How long a server may stay up before the stop is sent again. A stop that arrives while a server is still starting
    /// can be lost; sending it again makes the wait recover instead of running to `stop_timeout`.
    pub stop_retry: Duration,
    /// How long a restarted server has to come back online (`gameUpdates.healthTimeoutMin`, default 10 min).
    pub health_timeout: Duration,
    pub health_poll: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            steam_timeout: steamcmd::DEFAULT_RUN_TIMEOUT,
            stop_timeout: Duration::from_secs(90),
            stop_poll: Duration::from_secs(2),
            stop_retry: Duration::from_secs(10),
            health_timeout: Duration::from_secs(10 * 60),
            health_poll: Duration::from_secs(1),
        }
    }
}

/// The files and folders the flow uses, under the data directory.
#[derive(Debug, Clone)]
pub struct UpdatePaths {
    /// `state/updates-history.json`.
    pub history_file: PathBuf,
    /// `state/build-versions.json`, shared with the build check.
    pub build_state_file: PathBuf,
    /// `state/auto-update-settings.json`.
    pub auto_update_file: PathBuf,
    /// `jobs/update`, one log per update.
    pub logs_dir: PathBuf,
    /// The managed SteamCMD, used when a server has no usable recorded copy.
    pub managed_steamcmd: PathBuf,
}

impl UpdatePaths {
    pub fn for_data_dir(data_dir: &Path) -> Self {
        let state = data_dir.join("state");
        Self {
            history_file: state.join("updates-history.json"),
            build_state_file: state.join("build-versions.json"),
            auto_update_file: state.join("auto-update-settings.json"),
            logs_dir: data_dir.join("jobs").join("update"),
            managed_steamcmd: steamcmd::managed_exe(data_dir),
        }
    }
}

/// Node's `beforeUpdateEnabled`: a server's own choice wins, `null` means none, and only an explicit `true` is on.
pub fn before_update_enabled(server_choice: Option<bool>, panel_setting: bool) -> bool {
    server_choice.unwrap_or(panel_setting)
}

/// What the update service needs from the rest of the program.
pub struct Deps {
    pub store: Arc<ServerStore>,
    pub ops: Ops,
    pub control: Arc<dyn ServerControl>,
    pub backups: Arc<dyn BackupClient>,
    pub app_info: Arc<dyn AppInfoSource>,
    pub activity: Arc<Activity>,
    pub paths: UpdatePaths,
    /// Whether a server is backed up before its update, resolved per server (Node's `beforeUpdateEnabled` with the
    /// server's option and the panel setting).
    pub backup_policy: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

/// Something that happened during an update, for the caller to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateEvent {
    Phase {
        server: String,
        phase: &'static str,
    },
    Line {
        server: String,
        text: String,
    },
    Finished {
        server: String,
        outcome: &'static str,
    },
}

/// Receives [`UpdateEvent`]s as they happen.
pub type EventSink = Arc<dyn Fn(&UpdateEvent) + Send + Sync>;

/// Options for one update.
#[derive(Clone, Default)]
pub struct UpdateOptions {
    /// Start the servers that were running again once the update is done (Node's `restart`).
    pub restart: bool,
    /// Back the servers up first. `None` asks the service's policy for each server.
    pub backup: Option<bool>,
    /// Go on when the backup fails (Node's `proceedWithoutBackup`).
    pub proceed_without_backup: bool,
    /// Ends the SteamCMD run and the update with it.
    pub cancel: CancelToken,
    pub events: Option<EventSink>,
}

// ---- errors and results -------------------------------------------------------------------------------------------

/// A refusal that is not a failure of the update: the code and the plain-English reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

/// Why an update or rollback did not happen, or did not finish.
#[derive(Debug)]
pub enum UpdateError {
    NotFound(String),
    NotConfigured(String),
    SteamCmdMissing,
    Busy(BusyError),
    BackupFailed {
        servers: String,
        message: String,
    },
    /// The servers did not stop in time. Nothing was run; the ones that were running were started again.
    Stop(String),
    /// SteamCMD did not confirm the update. `rolled_back` says whether the saves were put back.
    Steam {
        message: String,
        rolled_back: bool,
    },
    Refused(Refusal),
    Restore(String),
    Cancelled,
    Storage(String),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(name) => write!(f, "{name} was not found."),
            Self::NotConfigured(name) => write!(f, "No update is configured for {name}."),
            Self::SteamCmdMissing => f.write_str(
                "SteamCMD isn't installed yet, so nothing was stopped. Download it from Settings first.",
            ),
            Self::Busy(busy) => write!(f, "{busy}"),
            Self::BackupFailed { servers, message } => write!(
                f,
                "Backup before the update failed for {servers} ({message}), so the update was not run. Servers that were running have been started again."
            ),
            Self::Stop(message) => f.write_str(message),
            Self::Steam { message, .. } => f.write_str(message),
            Self::Refused(refusal) => f.write_str(&refusal.message),
            Self::Restore(message) => write!(f, "The rollback failed: {message}"),
            Self::Cancelled => f.write_str("The update was cancelled before anything was stopped."),
            Self::Storage(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for UpdateError {}

impl From<BusyError> for UpdateError {
    fn from(err: BusyError) -> Self {
        Self::Busy(err)
    }
}

impl UpdateError {
    /// The machine-readable code the routes answer with.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Busy(_) => "server_busy",
            Self::BackupFailed { .. } => "backup_failed",
            Self::Refused(refusal) => refusal.code,
            Self::Cancelled => "cancelled",
            _ => "update_failed",
        }
    }
}

/// How a server's installed build compares with the remote one on its branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckStatus {
    UpToDate,
    Outdated,
    /// The remote build is known, but the installed one cannot be read from the app manifest.
    InstalledUnknown,
    /// SteamCMD could not answer (or did not report the branch). The reason is what it said.
    RemoteUnreachable(String),
}

/// The result of [`UpdateService::check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheck {
    pub server: String,
    pub app_id: u32,
    pub branch: String,
    pub installed: Option<String>,
    pub remote: Option<String>,
    pub status: CheckStatus,
}

/// What a successful update did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateReport {
    /// The servers updated together (the ARK shared install, or the one server).
    pub group: Vec<String>,
    /// The `at` of the history records written for this update.
    pub at: String,
    pub log_path: PathBuf,
    /// Servers started again, which are waiting for the health check. Pass them to
    /// [`UpdateService::spawn_health_watch`] (or [`UpdateService::watch_health`]) to settle their history records.
    pub restarted: Vec<String>,
    /// Servers that could not be started after the update, with the reason. Their records are already `failed`.
    pub failed_starts: Vec<(String, String)>,
    pub backup_ids: Vec<(String, String)>,
    pub backup_skipped: Vec<(String, String)>,
    pub warnings: Vec<String>,
}

/// The result of a rollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackReport {
    pub backup_id: String,
    pub restarted: bool,
    /// Game files are never rolled back (Node: `binariesRolledBack: false`).
    pub binaries_rolled_back: bool,
    pub warnings: Vec<String>,
}

/// Whether the newest update can be rolled back, and why not when it cannot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackState {
    pub available: bool,
    pub reason: Option<String>,
    pub backup_id: Option<String>,
}

/// The outcome of the health watch for a restarted server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Ok,
    Failed,
}

// ---- pure helpers -------------------------------------------------------------------------------------------------

pub(crate) fn text_of(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

pub(crate) fn name_of(value: &Value) -> Option<&str> {
    value.get("name")?.as_str()
}

/// `updateAppId` as the build check reads it: digits, stored as text or as a number.
pub(crate) fn app_id_text(value: &Value) -> Option<String> {
    match value.get("updateAppId")? {
        Value::String(text) => Some(text.trim().to_string()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

pub(crate) fn app_id_of(value: &Value) -> Option<u32> {
    app_id_text(value).and_then(|text| build_tracker::parse_app_id(&text))
}

pub(crate) fn branch_of(value: &Value) -> Option<String> {
    text_of(value, "updateBranch")
}

pub(crate) fn install_dir_of(value: &Value) -> Option<String> {
    text_of(value, "installDir")
}

pub(crate) fn steam_cmd_path_of(value: &Value) -> Option<PathBuf> {
    text_of(value, "steamCmdPath").map(PathBuf::from)
}

pub(crate) fn value_for<'a>(all: &'a [Value], name: &str) -> Option<&'a Value> {
    all.iter().find(|value| name_of(value) == Some(name))
}

/// The servers updated together with `server` (Node's `getUpdateGroup`). An ARK server shares its install folder with
/// every other ARK server that has the same `installDir`, so they are all stopped and updated as one.
pub fn update_group(all: &[Value], server: &Value) -> Vec<String> {
    let own = name_of(server).unwrap_or_default().to_string();
    if text_of(server, "type").as_deref() == Some("ark") {
        let dir = install_dir_of(server);
        let group: Vec<String> = all
            .iter()
            .filter(|s| text_of(s, "type").as_deref() == Some("ark"))
            .filter(|s| install_dir_of(s) == dir)
            .filter_map(name_of)
            .map(str::to_string)
            .collect();
        if !group.is_empty() {
            return group;
        }
    }
    vec![own]
}

/// The build a server's install is on: from its install folder's app manifest. None when it cannot be read.
pub(crate) fn build_on_disk(value: &Value) -> Option<String> {
    let dir = install_dir_of(value)?;
    let app_id = app_id_text(value)?;
    installed_build(Path::new(&dir), &app_id)
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn epoch_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn storage(err: impl std::fmt::Display) -> UpdateError {
    UpdateError::Storage(err.to_string())
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn emit(sink: &Option<EventSink>, event: UpdateEvent) {
    if let Some(sink) = sink {
        sink(&event);
    }
}

fn open_log(path: &Path) -> Result<File, UpdateError> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(storage)?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(storage)
}

/// Writes a line to the update log. The log exists once SteamCMD is about to run (as Node's does), so lines written before
/// that are dropped: a refused or failed update before SteamCMD leaves no log file.
fn write_log(log: &StdMutex<Option<File>>, line: &str) {
    let mut slot = log.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(file) = slot.as_mut() {
        let _ = writeln!(file, "{line}");
    }
}

fn history_record(
    at: &str,
    from: Option<String>,
    to: Option<String>,
    branch: Option<String>,
    backup: Option<&str>,
    outcome: &str,
) -> Value {
    json!({
        "at": at,
        "fromBuild": from,
        "toBuild": to,
        "branch": branch,
        "backupId": backup,
        "outcome": outcome,
    })
}

/// Why the newest update cannot be rolled back, or `None` when it can (Node's `rollbackRefusal`).
pub fn rollback_refusal(record: Option<&Value>) -> Option<Refusal> {
    let refuse = |code: &'static str, message: &str| {
        Some(Refusal {
            code,
            message: message.to_string(),
        })
    };
    let Some(record) = record else {
        return refuse(
            "no_update",
            "There is no update to roll back for this server.",
        );
    };
    if record
        .get("rolledBackAt")
        .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
    {
        return refuse(
            "already_rolled_back",
            "That update has already been rolled back.",
        );
    }
    let has_backup = record
        .get("backupId")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty());
    if !has_backup {
        return refuse(
            "no_backup",
            "The panel did not back this server up before that update, so there is nothing to roll back to.",
        );
    }
    if record.get("outcome").and_then(Value::as_str) == Some("checking") {
        return refuse(
            "still_checking",
            "The panel is still waiting to see if the server comes back after the update. Try again in a moment.",
        );
    }
    None
}

// ---- the service --------------------------------------------------------------------------------------------------

/// The update flow. Cheap to share: wrap it in an `Arc` for the health watch and the auto-update rollout.
pub struct UpdateService {
    store: Arc<ServerStore>,
    ops: Ops,
    control: Arc<dyn ServerControl>,
    backups: Arc<dyn BackupClient>,
    app_info: Arc<dyn AppInfoSource>,
    activity: Arc<Activity>,
    paths: UpdatePaths,
    backup_policy: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub tuning: Tuning,
    /// Serialises read-modify-write of the history file within this process.
    history_lock: StdMutex<()>,
}

impl UpdateService {
    pub fn new(deps: Deps) -> Self {
        Self {
            store: deps.store,
            ops: deps.ops,
            control: deps.control,
            backups: deps.backups,
            app_info: deps.app_info,
            activity: deps.activity,
            paths: deps.paths,
            backup_policy: deps.backup_policy,
            tuning: Tuning::default(),
            history_lock: StdMutex::new(()),
        }
    }

    pub fn with_tuning(mut self, tuning: Tuning) -> Self {
        self.tuning = tuning;
        self
    }

    pub fn store(&self) -> &ServerStore {
        &self.store
    }

    pub fn paths(&self) -> &UpdatePaths {
        &self.paths
    }

    fn note(&self, kind: &str, server: &str, level: Level, message: String) {
        self.activity.log(ActivityEvent {
            kind: kind.to_string(),
            server: Some(server.to_string()),
            level,
            message,
            data: None,
        });
    }

    async fn value_of(&self, name: &str) -> Result<Value, UpdateError> {
        self.store
            .get(name)
            .await
            .ok_or_else(|| UpdateError::NotFound(name.to_string()))
    }

    // ---- check ----------------------------------------------------------------------------------------------------

    /// Compares a server's installed build with the remote build on its branch. Changes nothing.
    pub async fn check(&self, name: &str) -> Result<UpdateCheck, UpdateError> {
        let server = self.value_of(name).await?;
        let app_id =
            app_id_of(&server).ok_or_else(|| UpdateError::NotConfigured(name.to_string()))?;
        let branch = steamcmd::effective_branch(branch_of(&server).as_deref()).to_string();
        let exe = steamcmd::resolve_exe(
            steam_cmd_path_of(&server).as_deref(),
            &self.paths.managed_steamcmd,
        );

        let remote = match self.app_info.app_info(&exe, app_id).await {
            Err(err) => Err(err.to_string()),
            Ok(text) => build_tracker::branch_build_id(&text, &branch)
                .ok_or_else(|| format!("SteamCMD did not report a build for the {branch} branch.")),
        };
        let installed = build_on_disk(&server);
        let (remote, status) = match remote {
            Err(reason) => (None, CheckStatus::RemoteUnreachable(reason)),
            Ok(build) => {
                let status = match &installed {
                    Some(on_disk) if *on_disk == build => CheckStatus::UpToDate,
                    Some(_) => CheckStatus::Outdated,
                    None => CheckStatus::InstalledUnknown,
                };
                (Some(build), status)
            }
        };
        Ok(UpdateCheck {
            server: name.to_string(),
            app_id,
            branch,
            installed,
            remote,
            status,
        })
    }

    // ---- update ---------------------------------------------------------------------------------------------------

    /// Updates a server (and its ARK shared-install siblings). Holds the server's lock for the whole run. Health of
    /// restarted servers is settled afterwards by [`Self::watch_health`].
    pub async fn update(
        &self,
        name: &str,
        opts: UpdateOptions,
    ) -> Result<UpdateReport, UpdateError> {
        if opts.cancel.is_cancelled() {
            return Err(UpdateError::Cancelled);
        }
        let server = self.value_of(name).await?;
        let app_id =
            app_id_of(&server).ok_or_else(|| UpdateError::NotConfigured(name.to_string()))?;
        let exe = steamcmd::resolve_exe(
            steam_cmd_path_of(&server).as_deref(),
            &self.paths.managed_steamcmd,
        );
        // Checked before anything is stopped.
        if !exe.is_file() {
            return Err(UpdateError::SteamCmdMissing);
        }

        let all = self.store.all().await;
        let group = update_group(&all, &server);
        // Every server in the group is locked before anything is stopped; one busy server refuses the whole update.
        let mut guards: Vec<OpGuard> = Vec::with_capacity(group.len());
        for member in &group {
            guards.push(self.ops.try_acquire(member, "updating")?);
        }
        let members: Vec<(String, Value)> = group
            .iter()
            .map(|member| {
                (
                    member.clone(),
                    value_for(&all, member).cloned().unwrap_or(Value::Null),
                )
            })
            .collect();
        let outcome = self.run_locked(name, app_id, &exe, members, &opts).await;
        drop(guards);
        outcome
    }

    async fn run_locked(
        &self,
        name: &str,
        app_id: u32,
        exe: &Path,
        members: Vec<(String, Value)>,
        opts: &UpdateOptions,
    ) -> Result<UpdateReport, UpdateError> {
        let sink = opts.events.clone();
        let group: Vec<String> = members.iter().map(|(member, _)| member.clone()).collect();
        let server = members
            .iter()
            .find(|(member, _)| member == name)
            .map(|(_, value)| value.clone())
            .unwrap_or(Value::Null);
        let mut warnings: Vec<String> = Vec::new();

        // Who was running, so a failed update can put it back as it was.
        let mut was_running = Vec::new();
        for member in &group {
            if self.control.is_running(member).await {
                was_running.push(member.clone());
            }
        }

        let at = now_iso();
        let log_path = self
            .paths
            .logs_dir
            .join(format!("{}-{}.log", sanitize(name), epoch_ms()));
        let log: Arc<StdMutex<Option<File>>> = Arc::new(StdMutex::new(None));

        emit(
            &sink,
            UpdateEvent::Phase {
                server: name.to_string(),
                phase: "stopping",
            },
        );
        for member in &was_running {
            if let Err(message) = self.control.stop(member).await {
                write_log(&log, &format!("[update] couldn't stop {member}: {message}"));
            }
        }
        let still = self.wait_until_stopped(&group).await;
        if !still.is_empty() {
            self.restart_stopped(&was_running, &mut warnings, &log)
                .await;
            return Err(UpdateError::Stop(format!(
                "Timed out waiting for {} to stop. Update aborted — nothing was run.",
                still.join(", ")
            )));
        }

        // Backups are taken now, while every server in the group is stopped.
        let mut backup_ids: Vec<(String, String)> = Vec::new();
        let mut skipped: Vec<(String, String)> = Vec::new();
        let mut failed: Vec<(String, String)> = Vec::new();
        emit(
            &sink,
            UpdateEvent::Phase {
                server: name.to_string(),
                phase: "backing_up",
            },
        );
        for member in &group {
            let enabled = opts.backup.unwrap_or_else(|| (self.backup_policy)(member));
            if !enabled {
                skipped.push((
                    member.clone(),
                    "backup before update is switched off".to_string(),
                ));
                continue;
            }
            match self.backups.pre_update(member).await {
                BackupOutcome::Taken(id) => backup_ids.push((member.clone(), id)),
                BackupOutcome::Skipped(reason) => skipped.push((member.clone(), reason)),
                BackupOutcome::Failed(message) => failed.push((member.clone(), message)),
            }
        }
        if let Some((_, first)) = failed.first() {
            let names: Vec<&str> = failed.iter().map(|(n, _)| n.as_str()).collect();
            let names = names.join(", ");
            self.note(
                "update.backup_failed",
                name,
                Level::Error,
                format!("Backup before the update failed for {names}: {first}"),
            );
            if !opts.proceed_without_backup {
                self.restart_stopped(&was_running, &mut warnings, &log)
                    .await;
                return Err(UpdateError::BackupFailed {
                    servers: names,
                    message: first.clone(),
                });
            }
            self.note(
                "update.backup_skipped",
                name,
                Level::Warn,
                format!("Updating {names} without a backup, as asked: {first}"),
            );
        }

        let from_builds: Vec<(String, Option<String>)> = members
            .iter()
            .map(|(member, value)| (member.clone(), build_on_disk(value)))
            .collect();
        let attempt = Attempt {
            name: name.to_string(),
            app_id,
            members,
            was_running,
            from_builds,
            backup_ids,
            at,
            log: Arc::clone(&log),
            sink: sink.clone(),
            restart: opts.restart,
        };

        let mut job = AppJob::new(
            JobKind::Update,
            app_id,
            install_dir_of(&server).map(PathBuf::from),
        );
        job.branch = branch_of(&server);
        job.mod_name = text_of(&server, "updateMod");
        job.windows_files = text_of(&server, "steamPlatform").as_deref() == Some("windows");
        let mut run_options = JobOptions::new(self.tuning.steam_timeout);
        run_options.run.cancel = opts.cancel.clone();
        {
            let line_log = Arc::clone(&log);
            let line_sink = sink.clone();
            let server_name = name.to_string();
            run_options.run.on_line = Some(Box::new(move |line: &str| {
                write_log(&line_log, line);
                emit(
                    &line_sink,
                    UpdateEvent::Line {
                        server: server_name.clone(),
                        text: line.to_string(),
                    },
                );
            }));
        }
        // The log is created as SteamCMD is about to start, and the skipped backups are written into it then.
        let file = open_log(&log_path)?;
        *log.lock().unwrap_or_else(PoisonError::into_inner) = Some(file);
        for (member, reason) in &skipped {
            write_log(
                &log,
                &format!("[backup] {member} not backed up before the update: {reason}"),
            );
        }
        emit(
            &sink,
            UpdateEvent::Phase {
                server: name.to_string(),
                phase: "updating",
            },
        );
        let run = steamcmd::run_app_job(exe, &job, &mut run_options).await;
        drop(run_options);

        match run {
            Ok(_) => {
                self.finish_success(&attempt, skipped, log_path, warnings)
                    .await
            }
            Err(err) => {
                self.finish_failure(&attempt, err.to_string(), warnings)
                    .await
            }
        }
    }

    async fn finish_success(
        &self,
        attempt: &Attempt,
        skipped: Vec<(String, String)>,
        log_path: PathBuf,
        mut warnings: Vec<String>,
    ) -> Result<UpdateReport, UpdateError> {
        let server_branch = attempt
            .members
            .iter()
            .find(|(member, _)| *member == attempt.name)
            .and_then(|(_, value)| branch_of(value));
        let restarting: Vec<String> = if attempt.restart {
            attempt.was_running.clone()
        } else {
            Vec::new()
        };

        // Recorded before anything is started, so the health watch always finds a record to settle.
        for (member, value) in &attempt.members {
            let outcome = if restarting.contains(member) {
                "checking"
            } else {
                "updated"
            };
            let record = history_record(
                &attempt.at,
                attempt_build(&attempt.from_builds, member),
                build_on_disk(value),
                branch_of(value),
                attempt_backup(&attempt.backup_ids, member),
                outcome,
            );
            if let Err(err) = self.history_add(member, record) {
                warnings.push(format!(
                    "couldn't record the update history for {member}: {err}"
                ));
            }
        }

        let mut restarted = Vec::new();
        let mut failed_starts = Vec::new();
        for member in &restarting {
            emit(
                &attempt.sink,
                UpdateEvent::Phase {
                    server: attempt.name.clone(),
                    phase: "restarting",
                },
            );
            match self.control.start(member).await {
                Ok(()) => {
                    write_log(
                        &attempt.log,
                        &format!("[update-and-reboot] started {member}"),
                    );
                    restarted.push(member.clone());
                }
                Err(message) => {
                    write_log(
                        &attempt.log,
                        &format!("[update-and-reboot] failed to start {member}: {message}"),
                    );
                    if let Err(err) =
                        self.history_patch(member, &attempt.at, json!({ "outcome": "failed" }))
                    {
                        warnings.push(format!("couldn't record the outcome for {member}: {err}"));
                    }
                    self.note(
                        "update.failed",
                        member,
                        Level::Error,
                        format!(
                            "{member} couldn't be started after the update ({message}). Open its Logs tab, and the Update panel to roll back."
                        ),
                    );
                    failed_starts.push((member.clone(), message));
                }
            }
        }

        // The build is recorded as seen, so a later check does not announce it again.
        let to_build = build_on_disk(
            &attempt
                .members
                .iter()
                .find(|(member, _)| *member == attempt.name)
                .map(|(_, value)| value.clone())
                .unwrap_or(Value::Null),
        );
        if let Some(build) = to_build.as_deref() {
            let branch = steamcmd::effective_branch(server_branch.as_deref());
            if let Err(err) = build_tracker::mark_seen(
                &self.paths.build_state_file,
                attempt.app_id,
                branch,
                build,
            ) {
                warnings.push(format!("couldn't record the build as seen: {err}"));
            }
        }

        for warning in &warnings {
            write_log(&attempt.log, &format!("[update] {warning}"));
        }
        let outcome = if restarted.is_empty() {
            "updated"
        } else {
            "checking"
        };
        emit(
            &attempt.sink,
            UpdateEvent::Finished {
                server: attempt.name.clone(),
                outcome,
            },
        );
        Ok(UpdateReport {
            group: attempt
                .members
                .iter()
                .map(|(member, _)| member.clone())
                .collect(),
            at: attempt.at.clone(),
            log_path,
            restarted,
            failed_starts,
            backup_ids: attempt.backup_ids.clone(),
            backup_skipped: skipped,
            warnings,
        })
    }

    async fn finish_failure(
        &self,
        attempt: &Attempt,
        message: String,
        mut warnings: Vec<String>,
    ) -> Result<UpdateReport, UpdateError> {
        self.note(
            "update.failed",
            &attempt.name,
            Level::Error,
            format!("{} couldn't be updated: {message}", attempt.name),
        );
        emit(
            &attempt.sink,
            UpdateEvent::Phase {
                server: attempt.name.clone(),
                phase: "rolling_back",
            },
        );

        // The saves go back to the backup taken before the run. The servers are stopped, so nothing is written under them.
        let mut restored: Vec<String> = Vec::new();
        let mut restore_errors: Vec<String> = Vec::new();
        for (member, id) in &attempt.backup_ids {
            match self.backups.restore(member, id).await {
                Ok(()) => restored.push(member.clone()),
                Err(reason) => restore_errors.push(format!("{member}: {reason}")),
            }
        }
        let rolled_back = !restored.is_empty() && restore_errors.is_empty();
        if !restore_errors.is_empty() {
            self.note(
                "update.failed",
                &attempt.name,
                Level::Error,
                format!("The rollback failed for {}.", restore_errors.join("; ")),
            );
        }
        if !restored.is_empty() {
            self.note(
                "update.rolled_back",
                &attempt.name,
                Level::Info,
                format!(
                    "Rolled {} back to its backup from before the update. Game files were not rolled back.",
                    restored.join(", ")
                ),
            );
        }

        let rolled_at = now_iso();
        for (member, value) in &attempt.members {
            let rolled = restored.contains(member);
            let outcome = if rolled { "rolled_back" } else { "failed" };
            let mut record = history_record(
                &attempt.at,
                attempt_build(&attempt.from_builds, member),
                build_on_disk(value),
                branch_of(value),
                attempt_backup(&attempt.backup_ids, member),
                outcome,
            );
            if rolled {
                if let Value::Object(map) = &mut record {
                    map.insert("rolledBackAt".to_string(), Value::String(rolled_at.clone()));
                }
            }
            if let Err(err) = self.history_add(member, record) {
                warnings.push(format!(
                    "couldn't record the update history for {member}: {err}"
                ));
            }
        }

        let was_running = attempt.was_running.clone();
        self.restart_stopped(&was_running, &mut warnings, &attempt.log)
            .await;
        for warning in &warnings {
            write_log(&attempt.log, &format!("[update] {warning}"));
        }
        emit(
            &attempt.sink,
            UpdateEvent::Finished {
                server: attempt.name.clone(),
                outcome: "failed",
            },
        );

        let mut full = message;
        if !restore_errors.is_empty() {
            full = format!(
                "{full} The rollback also failed: {}.",
                restore_errors.join("; ")
            );
        }
        Err(UpdateError::Steam {
            message: full,
            rolled_back,
        })
    }

    /// Starts the given servers that are not running now. Failures are noted, not raised: this runs on the failure paths.
    async fn restart_stopped(
        &self,
        members: &[String],
        warnings: &mut Vec<String>,
        log: &StdMutex<Option<File>>,
    ) {
        for member in members {
            if self.control.is_running(member).await {
                continue;
            }
            if let Err(message) = self.control.start(member).await {
                let text = format!("couldn't start {member} after the update failed: {message}");
                write_log(log, &format!("[update] {text}"));
                warnings.push(text);
            }
        }
    }

    /// Polls until none of the group is running, or the stop timeout passes. Returns the ones still running.
    async fn wait_until_stopped(&self, group: &[String]) -> Vec<String> {
        let deadline = Instant::now() + self.tuning.stop_timeout;
        let mut next_retry = Instant::now() + self.tuning.stop_retry;
        loop {
            let mut still = Vec::new();
            for member in group {
                if self.control.is_running(member).await {
                    still.push(member.clone());
                }
            }
            if still.is_empty() || Instant::now() >= deadline {
                return still;
            }
            if Instant::now() >= next_retry {
                for member in &still {
                    // The first stop may have reached the server before it could act on it; the error, if any, is what
                    // the first attempt already reported.
                    let _ = self.control.stop(member).await;
                }
                next_retry = Instant::now() + self.tuning.stop_retry;
            }
            tokio::time::sleep(self.tuning.stop_poll).await;
        }
    }

    /// Waits for a restarted server to report online, then settles its history record: `ok` the first time it is seen
    /// online, `failed` when that does not happen within the health timeout.
    pub async fn watch_health(&self, name: &str, at: &str) -> Health {
        let deadline = Instant::now() + self.tuning.health_timeout;
        let health = loop {
            if self.control.is_running(name).await {
                break Health::Ok;
            }
            if Instant::now() >= deadline {
                break Health::Failed;
            }
            tokio::time::sleep(self.tuning.health_poll).await;
        };
        match health {
            Health::Ok => {
                if let Err(err) = self.history_patch(name, at, json!({ "outcome": "ok" })) {
                    self.note(
                        "update.verified",
                        name,
                        Level::Warn,
                        format!("couldn't record the outcome: {err}"),
                    );
                }
                self.note(
                    "update.verified",
                    name,
                    Level::Info,
                    format!("{name} is back online after the update."),
                );
            }
            Health::Failed => {
                if let Err(err) = self.history_patch(name, at, json!({ "outcome": "failed" })) {
                    self.note(
                        "update.failed",
                        name,
                        Level::Warn,
                        format!("couldn't record the outcome: {err}"),
                    );
                }
                let minutes = self.tuning.health_timeout.as_secs() / 60;
                self.note(
                    "update.failed",
                    name,
                    Level::Error,
                    format!(
                        "{name} did not come back online within {minutes} minutes after the update. Open its Logs tab, and the Update panel to roll back."
                    ),
                );
            }
        }
        health
    }

    /// Runs the health watch of every server an update restarted, in the background. Returns the handles.
    pub fn spawn_health_watch(this: &Arc<Self>, report: &UpdateReport) -> Vec<JoinHandle<Health>> {
        report
            .restarted
            .iter()
            .map(|name| {
                let service = Arc::clone(this);
                let name = name.clone();
                let at = report.at.clone();
                tokio::spawn(async move { service.watch_health(&name, &at).await })
            })
            .collect()
    }

    // ---- rollback -------------------------------------------------------------------------------------------------

    /// Whether the newest update can be rolled back right now, and why not when it cannot.
    pub async fn rollback_state(&self, name: &str) -> RollbackState {
        let record = self.history_list(name).pop();
        if let Some(refusal) = rollback_refusal(record.as_ref()) {
            return RollbackState {
                available: false,
                reason: Some(refusal.message),
                backup_id: None,
            };
        }
        if self.control.is_running(name).await {
            return RollbackState {
                available: false,
                reason: Some(
                    "Stop the server first. Rolling back replaces files the game is using."
                        .to_string(),
                ),
                backup_id: None,
            };
        }
        RollbackState {
            available: true,
            reason: None,
            backup_id: record.and_then(|r| text_of(&r, "backupId")),
        }
    }

    /// Puts the save files back as the newest update found them. Refused while the server runs or the newest update
    /// cannot be rolled back. Game files are not rolled back.
    pub async fn rollback(&self, name: &str, restart: bool) -> Result<RollbackReport, UpdateError> {
        self.value_of(name).await?;
        let _guard = self.ops.try_acquire(name, "rolling back")?;
        let record = self.history_list(name).pop();
        if let Some(refusal) = rollback_refusal(record.as_ref()) {
            return Err(UpdateError::Refused(refusal));
        }
        if self.control.is_running(name).await {
            return Err(UpdateError::Refused(Refusal {
                code: "server_running",
                message: "Stop the server first. Rolling back replaces files the game is using."
                    .to_string(),
            }));
        }
        let record = record.unwrap_or(Value::Null);
        let backup_id = text_of(&record, "backupId").unwrap_or_default();
        let at = text_of(&record, "at").unwrap_or_default();
        self.backups
            .restore(name, &backup_id)
            .await
            .map_err(UpdateError::Restore)?;

        let mut warnings = Vec::new();
        if let Err(err) = self.history_patch(
            name,
            &at,
            json!({ "outcome": "rolled_back", "rolledBackAt": now_iso() }),
        ) {
            warnings.push(format!("couldn't record the rollback: {err}"));
        }
        self.note(
            "update.rolled_back",
            name,
            Level::Info,
            format!("Rolled {name} back to its backup from before the update. Game files were not rolled back."),
        );
        let restarted = if restart {
            match self.control.start(name).await {
                Ok(()) => true,
                Err(message) => {
                    warnings.push(format!(
                        "couldn't start {name} after the rollback: {message}"
                    ));
                    false
                }
            }
        } else {
            false
        };
        Ok(RollbackReport {
            backup_id,
            restarted,
            binaries_rolled_back: false,
            warnings,
        })
    }

    // ---- history --------------------------------------------------------------------------------------------------

    /// The history file as a map of server name to records (anything else in it is dropped, as Node's `loadAll`).
    fn history_all(&self) -> Map<String, Value> {
        let mut all = Map::new();
        if let Ok(Some(Value::Object(map))) = read_json(&self.paths.history_file) {
            for (name, value) in map {
                if value.is_array() {
                    all.insert(name, value);
                }
            }
        }
        all
    }

    /// The server's records, oldest first. Nothing recorded, or a damaged file, gives an empty list.
    pub fn history_list(&self, name: &str) -> Vec<Value> {
        match self.history_all().get(name) {
            Some(Value::Array(list)) => list.clone(),
            _ => Vec::new(),
        }
    }

    fn history_add(&self, name: &str, record: Value) -> Result<(), UpdateError> {
        let _guard = self
            .history_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut all = self.history_all();
        let mut list = match all.get(name) {
            Some(Value::Array(list)) => list.clone(),
            _ => Vec::new(),
        };
        list.push(record);
        if list.len() > KEEP_RECORDS {
            let excess = list.len() - KEEP_RECORDS;
            list.drain(0..excess);
        }
        all.insert(name.to_string(), Value::Array(list));
        self.save_history(all)
    }

    /// Merges `patch` into the newest record with this `at`. Does nothing when that record has been trimmed away.
    fn history_patch(&self, name: &str, at: &str, patch: Value) -> Result<(), UpdateError> {
        let _guard = self
            .history_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut all = self.history_all();
        let Some(Value::Array(list)) = all.get_mut(name) else {
            return Ok(());
        };
        let Some(index) = list
            .iter()
            .rposition(|record| record.get("at").and_then(Value::as_str) == Some(at))
        else {
            return Ok(());
        };
        if let (Some(target), Value::Object(fields)) = (list[index].as_object_mut(), patch) {
            for (key, value) in fields {
                target.insert(key, value);
            }
        }
        self.save_history(all)
    }

    fn save_history(&self, all: Map<String, Value>) -> Result<(), UpdateError> {
        write_json_atomic(&self.paths.history_file, &Value::Object(all)).map_err(storage)
    }
}

/// One update in progress: what was decided before the SteamCMD run, read by the success and failure paths.
struct Attempt {
    name: String,
    app_id: u32,
    /// The group, each server with its entry as it was before the update.
    members: Vec<(String, Value)>,
    was_running: Vec<String>,
    from_builds: Vec<(String, Option<String>)>,
    backup_ids: Vec<(String, String)>,
    at: String,
    log: Arc<StdMutex<Option<File>>>,
    sink: Option<EventSink>,
    restart: bool,
}

fn attempt_build(builds: &[(String, Option<String>)], member: &str) -> Option<String> {
    builds
        .iter()
        .find(|(name, _)| name == member)
        .and_then(|(_, build)| build.clone())
}

fn attempt_backup<'a>(backups: &'a [(String, String)], member: &str) -> Option<&'a str> {
    backups
        .iter()
        .find(|(name, _)| name == member)
        .map(|(_, id)| id.as_str())
}
