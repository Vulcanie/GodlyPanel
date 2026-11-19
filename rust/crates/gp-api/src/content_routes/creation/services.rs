//! The update flow the daemon runs for the content owner (ADR-013): the update service with its real collaborators, and the
//! auto-update rollout that runs beside it. Built once per process (the routes, the loopback endpoint and the rollout share
//! it), on the first call with the content host.
//!
//! Collaborators:
//! - Process control: the process engine when the daemon runs it (`GP_PROCESS_OWNER=rust`), else Node's own control API.
//! - Backups: Node's backup routes over loopback, as the system identity (`loopback.rs`).
//! - Notices: the activity log. Node's Discord and RCON broadcasts stay in Node.
//! - Builds: SteamCMD's app info, through the update module's source.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use axum::http::Method;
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
use serde_json::{json, Value};

use super::loopback::{call, error_text, segment};
use crate::content::ContentHost;
use crate::ops_routes::backups::RustBackups;

/// What the daemon keeps running for the content owner.
pub struct Services {
    pub update: Arc<UpdateService>,
    /// The backup outcome of each server in the update in progress, for the answer the loopback endpoint gives.
    pub backups: Arc<NodeBackups>,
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
    let backups = Arc::new(NodeBackups::new(host.clone()));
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
    backups: &Arc<NodeBackups>,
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

/// Process control: the engine when the daemon runs it; otherwise Node's control routes, with "running" read from Node's
/// status (an unreadable status counts as running, so a stop is waited for rather than assumed).
struct ProcessControl {
    host: Arc<ContentHost>,
}

impl ServerControl for ProcessControl {
    fn is_running<'a>(&'a self, name: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            if let Some(process) = self.host.process.get() {
                return EngineControl::new(process.engine.clone())
                    .is_running(name)
                    .await;
            }
            match call(&self.host, Method::GET, "/api/status", None).await {
                Ok((200, body)) => body
                    .get(name)
                    .and_then(|s| s.get("online"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                _ => true,
            }
        })
    }

    fn stop<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.control(name, "stop").await })
    }

    fn start<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move { self.control(name, "start").await })
    }
}

impl ProcessControl {
    async fn control(&self, name: &str, action: &str) -> Result<(), String> {
        if let Some(process) = self.host.process.get() {
            let engine = EngineControl::new(process.engine.clone());
            return match action {
                "stop" => engine.stop(name).await,
                _ => engine.start(name).await,
            };
        }
        let path = format!("/api/control/{}/{action}", segment(name));
        match call(&self.host, Method::POST, &path, None).await? {
            (200, _) => Ok(()),
            (status, body) => Err(error_text(status, &body)),
        }
    }
}

/// Backups through Node's backup routes, as the system identity. The routes answer once the backup or restore is over, and
/// the outcome of each server is kept for the answer the loopback endpoint gives.
pub struct NodeBackups {
    host: Arc<ContentHost>,
    outcomes: StdMutex<HashMap<String, BackupOutcome>>,
}

impl NodeBackups {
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
        // With the ops owner the backup is taken on the service (ADR-014); Node is asked only when there is none.
        if let Some(ops) = self.host.ops.get() {
            return BackupClient::pre_update(&RustBackups::new(ops.clone()), name).await;
        }
        let path = format!("/api/server/{}/backups", segment(name));
        let body = json!({ "kind": "pre-update" });
        match call(&self.host, Method::POST, &path, Some(body)).await {
            Ok((200, reply)) => match reply.pointer("/backup/id").and_then(Value::as_str) {
                Some(id) => BackupOutcome::Taken(id.to_string()),
                None => BackupOutcome::Failed("Node answered without a backup id.".into()),
            },
            Ok((_, reply)) => {
                let code = reply
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let message = error_text(0, &reply);
                if matches!(code, "no_paths" | "nothing_to_back_up") {
                    BackupOutcome::Skipped(message)
                } else {
                    BackupOutcome::Failed(message)
                }
            }
            Err(message) => BackupOutcome::Failed(message),
        }
    }
}

impl BackupClient for NodeBackups {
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
            if let Some(ops) = self.host.ops.get() {
                return BackupClient::restore(&RustBackups::new(ops.clone()), name, backup_id)
                    .await;
            }
            let path = format!(
                "/api/server/{}/backups/{}/restore",
                segment(name),
                segment(backup_id)
            );
            let body = json!({ "confirm": true, "wait": true, "restart": false });
            match call(&self.host, Method::POST, &path, Some(body)).await? {
                (200, _) => Ok(()),
                (status, reply) => Err(error_text(status, &reply)),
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
