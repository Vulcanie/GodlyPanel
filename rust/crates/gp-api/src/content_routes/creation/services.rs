//! The update flow the daemon runs for the content owner (ADR-013): the update service with its real collaborators, and the
//! auto-update rollout that runs beside it. Built once per process (the routes, the loopback endpoint and the rollout share
//! it), on the first call with the content host.
//!
//! Collaborators:
//! - Process control: the process engine (`host.process`). Without it an update cannot stop or start a server, and says so.
//! - Backups: the ops service (`host.ops`). Without it the pre-update backup fails, and says so.
//! - Notices: the activity log. The Discord and RCON broadcasts go through the integrations and the engine.
//! - Builds: SteamCMD's app info, through the update module's source.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use gp_core::paths::DataDirs;
use gp_install::auto_update::{AutoUpdater, Notifier};
use gp_install::build_tracker::BoxFuture;
use gp_install::steamcmd::{self, CancelToken};
use gp_install::update::{
    BackupClient, BackupOutcome, Deps, EngineControl, ServerControl, SteamAppInfo, Tuning,
    UpdatePaths, UpdateService,
};
use gp_process::activity::{Activity, ActivityEvent, Level};
use gp_process::ops::Ops;
use serde_json::Value;

use crate::content::ContentHost;
use crate::ops_routes::backups::RustBackups;

/// The message when a part of the update needs the process engine or the ops service and the daemon runs without it.
const NO_ENGINE: &str = "the process engine is not running";
const NO_OPS: &str = "the ops service is not running";

/// What the daemon keeps running for the content owner.
pub struct Services {
    pub update: Arc<UpdateService>,
    /// The backup outcome of each server in the update in progress, for the answer the loopback endpoint gives.
    pub backups: Arc<Backups>,
    /// The update's locks, for "is an update running" answers.
    pub ops: Ops,
    /// The activity log the update writes to.
    pub activity: Arc<Activity>,
    /// The host, for the settings each update reads when it starts.
    host: Arc<ContentHost>,
    /// Held so the rollout's shutdown token is never cancelled by being dropped.
    _shutdown: CancelToken,
}

static SERVICES: OnceLock<Arc<Services>> = OnceLock::new();

/// The shared services. The first call builds them and starts the auto-update rollout when the build check is on.
pub fn services(host: &Arc<ContentHost>) -> Arc<Services> {
    SERVICES.get_or_init(|| build(host)).clone()
}

fn build(host: &Arc<ContentHost>) -> Arc<Services> {
    let data = host.dirs.data_dir.clone();
    let config = config_of(&host.dirs);
    // The update holds its own locks: the engine takes its own lock for every start and stop it does, so sharing one set would
    // refuse the update's own stops.
    let ops = Ops::new(None);
    let activity = Arc::new(Activity::new(
        data.join("state").join("activity.jsonl"),
        None,
    ));
    let backups = Arc::new(Backups::new(host.clone()));
    let update = Arc::new(UpdateService::new(deps(host, &ops, &backups, &activity)));
    let shutdown = CancelToken::new();
    let enabled = config
        .pointer("/polling/enableBuildCheck")
        .and_then(Value::as_bool)
        == Some(true);
    if enabled {
        let every = config
            .pointer("/polling/buildCheckMs")
            .and_then(Value::as_u64)
            .unwrap_or(900_000);
        let source = Arc::new(SteamAppInfo {
            timeout: steamcmd::DEFAULT_RUN_TIMEOUT,
            max_attempts: steamcmd::MAX_ATTEMPTS,
        });
        let updater = AutoUpdater::new(
            update.clone(),
            source,
            Arc::new(Notices {
                activity: activity.clone(),
                host: host.clone(),
            }),
        );
        tokio::spawn(updater.run(Duration::from_millis(every), shutdown.clone()));
        tracing::info!("the auto-update rollout is on (polling.enableBuildCheck)");
    }
    Arc::new(Services {
        update,
        backups,
        ops,
        activity,
        host: host.clone(),
        _shutdown: shutdown,
    })
}

/// The collaborators of one update service over the shared locks, store and backup client.
fn deps(
    host: &Arc<ContentHost>,
    ops: &Ops,
    backups: &Arc<Backups>,
    activity: &Arc<Activity>,
) -> Deps {
    let policy_host = host.clone();
    Deps {
        store: host.servers.clone(),
        ops: ops.clone(),
        control: Arc::new(ProcessControl { host: host.clone() }),
        backups: backups.clone(),
        app_info: Arc::new(SteamAppInfo {
            timeout: steamcmd::DEFAULT_RUN_TIMEOUT,
            max_attempts: steamcmd::MAX_ATTEMPTS,
        }),
        activity: activity.clone(),
        paths: UpdatePaths::for_data_dir(&host.dirs.data_dir),
        backup_policy: Arc::new(move |name: &str| backup_before_update(&policy_host, name)),
    }
}

impl Services {
    /// An update service for one update: the same locks, store and backups, with the health timeout the settings hold now
    /// (Node reads `gameUpdates.healthTimeoutMin` when an update starts, not when the daemon does).
    pub fn updater(&self) -> UpdateService {
        let minutes = config_of(&self.host.dirs)
            .pointer("/gameUpdates/healthTimeoutMin")
            .and_then(Value::as_u64)
            .unwrap_or(10);
        let tuning = Tuning {
            health_timeout: Duration::from_secs(minutes * 60),
            ..Tuning::default()
        };
        UpdateService::new(deps(&self.host, &self.ops, &self.backups, &self.activity))
            .with_tuning(tuning)
    }
}

/// `config.json`, read the way Node reads it; a missing or damaged file is empty.
pub fn config_of(dirs: &DataDirs) -> Value {
    std::fs::read_to_string(dirs.config_path())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null)
}

/// Whether a server is backed up before its update: its own choice, else the panel setting (Node's beforeUpdateEnabled).
fn backup_before_update(host: &ContentHost, name: &str) -> bool {
    let options =
        std::fs::read_to_string(host.dirs.data_dir.join("state").join("server-options.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .unwrap_or(Value::Null);
    let own = options
        .get(name)
        .and_then(|s| s.get("backup"))
        .and_then(|b| b.get("beforeUpdate"))
        .and_then(Value::as_bool);
    let panel = config_of(&host.dirs)
        .pointer("/backups/beforeUpdate")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    own.unwrap_or(panel)
}

/// Process control through the process engine. With no engine every stop and start fails, and "running" is answered as
/// running, so a stop is attempted rather than assumed unneeded.
struct ProcessControl {
    host: Arc<ContentHost>,
}

impl ProcessControl {
    fn engine(&self) -> Result<EngineControl, String> {
        self.host
            .process
            .get()
            .map(|process| EngineControl::new(process.engine.clone()))
            .ok_or_else(|| NO_ENGINE.to_string())
    }
}

impl ServerControl for ProcessControl {
    fn is_running<'a>(&'a self, name: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            match self.engine() {
                Ok(engine) => engine.is_running(name).await,
                Err(_) => true,
            }
        })
    }

    fn stop<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.engine()?.stop(name).await })
    }

    fn start<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.engine()?.start(name).await })
    }
}

/// Backups through the ops service. The outcome of each server is kept for the answer the loopback endpoint gives.
pub struct Backups {
    host: Arc<ContentHost>,
    outcomes: StdMutex<HashMap<String, BackupOutcome>>,
}

impl Backups {
    pub fn new(host: Arc<ContentHost>) -> Self {
        Self {
            host,
            outcomes: StdMutex::new(HashMap::new()),
        }
    }

    /// The backup outcome recorded for a server in the update in progress.
    pub fn outcome_of(&self, name: &str) -> Option<BackupOutcome> {
        lock(&self.outcomes).get(name).cloned()
    }

    /// Forgets a server's earlier outcome, when its update starts.
    pub fn forget(&self, name: &str) {
        lock(&self.outcomes).remove(name);
    }

    async fn take_backup(&self, name: &str) -> BackupOutcome {
        match self.host.ops.get() {
            Some(ops) => BackupClient::pre_update(&RustBackups::new(ops.clone()), name).await,
            None => BackupOutcome::Failed(NO_OPS.into()),
        }
    }
}

impl BackupClient for Backups {
    fn pre_update<'a>(&'a self, name: &'a str) -> BoxFuture<'a, BackupOutcome> {
        Box::pin(async move {
            let outcome = self.take_backup(name).await;
            lock(&self.outcomes).insert(name.to_string(), outcome.clone());
            outcome
        })
    }

    fn restore<'a>(
        &'a self,
        name: &'a str,
        backup_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            match self.host.ops.get() {
                Some(ops) => {
                    BackupClient::restore(&RustBackups::new(ops.clone()), name, backup_id).await
                }
                None => Err(NO_OPS.into()),
            }
        })
    }
}

fn lock<T>(m: &StdMutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the update and rollout messages go: the activity log.
struct Notices {
    activity: Arc<Activity>,
    host: Arc<ContentHost>,
}

impl Notices {
    fn log(&self, kind: &str, server: Option<&str>, message: &str) {
        self.activity.log(ActivityEvent {
            kind: kind.to_string(),
            server: server.map(str::to_string),
            level: Level::Info,
            message: message.to_string(),
            data: None,
        });
    }
}

impl Notifier for Notices {
    fn alert<'a>(&'a self, message: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.log("update.alert", None, message);
            if let Some(send) = self.host.alerts.get() {
                send(message.to_string());
            }
        })
    }

    fn broadcast<'a>(&'a self, server: &'a str, message: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.log("update.notice", Some(server), message);
            // With the integrations owner the players are told in the game too (Node's `broadcastToGroup`).
            if self.host.alerts.get().is_some() {
                if let Some(process) = self.host.process.get() {
                    if let Some(entry) = process.engine.servers.get(server) {
                        let _ = gp_process::lifecycle::broadcast(&process.engine, &entry, message)
                            .await;
                    }
                }
            }
        })
    }
}
