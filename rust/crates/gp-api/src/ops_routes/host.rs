//! The ops owner (ADR-014): the backup service, the offsite copies and the rest of the ops routes, built over
//! the content host and the process engine. Held by the content host too (`ContentHost::ops`), so the update flow's backups go
//! through the same service.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

use chrono::Utc;
use gp_backup::create::{create_backup as make_backup, CreateRequest, Created, Deps};
use gp_backup::destinations::DestinationStore;
use gp_backup::layout::server_dir_name;
use gp_backup::manage::sweep_partial_backups;
use gp_backup::overview::{backup_overview, Overview};
use gp_backup::ports::{ServerView, SleepSettle};
use gp_backup::replication::{Replicator, ServerSlot};
use gp_backup::restore::{restore_backup, RealFiles, RestoreRequest, RestoreResult};
use gp_backup::specs::Env;
use gp_backup::types::BackupError;
use gp_process::activity::Activity;
use gp_process::ops::{OpEvent, Ops};
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use super::adapters::{
    activity_listener, destinations, server_view, settle, EngineGate, EngineRcon, Events,
    PackIndex, ServerIndex, SystemDisk,
};
use super::config::PanelConfig;
use super::ops_runtime::{self, OpsRuntime};
use crate::content::ContentHost;
use crate::host::ProcessHost;

/// Something that keeps per-server state the panel drops when a server is deleted (the scheduler, the metrics history).
pub trait ServerForget: Send + Sync {
    fn forget_server(&self, name: &str);
}

/// What the ops routes and the background work share.
pub struct OpsHost {
    pub content: Arc<ContentHost>,
    pub process: Arc<ProcessHost>,
    pub config: Arc<PanelConfig>,
    pub env: Env,
    pub events: Arc<Events>,
    pub gate: EngineGate,
    pub rcon: EngineRcon,
    pub disk: SystemDisk,
    pub settle: SleepSettle,
    pub destinations: Arc<DestinationStore>,
    pub replicator: Arc<Replicator>,
    pub servers: Arc<ServerIndex>,
    pub packs: PackIndex,
    /// The lock a backup, a restore or a recompress holds on its server. Separate from the engine's own lock, which the
    /// service takes for each stop and start it makes.
    pub locks: Ops,
    /// The scheduler, set by `scheduler_runtime::start` at start-up. Forgetting a server takes it out of the schedules.
    pub scheduler: OnceLock<Arc<super::scheduler_runtime::Schedules>>,
    /// The metrics and storage history (agent J's runtime), told when a server is forgotten. Set once at start-up.
    pub ops: OnceLock<Arc<dyn ServerForget>>,
    /// The metrics history, the storage cache and the disk watch (agent J's `ops_runtime`).
    pub runtime: Arc<OpsRuntime>,
}

fn not_found() -> BackupError {
    BackupError::new("not_found", 404, "Server not found")
}

impl OpsHost {
    /// Builds the host over the content host and the process engine. `games_dir` is where the game packs (`*.toml`) are.
    pub async fn open(
        content: Arc<ContentHost>,
        process: Arc<ProcessHost>,
        games_dir: &Path,
    ) -> Result<Arc<OpsHost>, String> {
        let dirs = content.dirs.clone();
        let config = Arc::new(PanelConfig::new(dirs.clone()));
        let activity = Activity::new(
            dirs.data_dir.join("state").join("activity.jsonl"),
            Some(activity_listener(process.clone())),
        );
        let events = Arc::new(Events::new(activity, process.feed.clone()));
        let servers = Arc::new(ServerIndex::new(config.clone()));
        servers.refresh(&content).await;
        let destinations = Arc::new(destinations(&dirs, config.clone()));
        let replicator = Arc::new(Replicator::open(
            dirs.data_dir.join("state").join("replication.json"),
            dirs.data_dir
                .join("state")
                .join("backup-destination-alerts.json"),
            destinations.clone(),
            config.clone(),
            servers.clone(),
            events.clone(),
        ));
        let engine = process.engine.clone();
        // Announced like the engine's own jobs, so the screen holds back the buttons that would be refused.
        let locks = {
            let (hub, engine_ops) = (process.hub.clone(), engine.ops.clone());
            Ops::new(Some(Arc::new(move |e: OpEvent| {
                let operation = engine_ops.current(&e.server_name).or(e.operation);
                hub.broadcast_all(&json!({
                    "type": "server_operation",
                    "serverName": e.server_name,
                    "operation": operation,
                }));
            })))
        };
        let _ = process.extra_ops.set(locks.clone());
        Ok(Arc::new(OpsHost {
            env: Env::from_process(Some(dirs.data_dir.clone())),
            content,
            gate: EngineGate::new(engine.clone(), process.poller.clone()),
            rcon: EngineRcon::new(engine),
            process,
            config,
            events,
            disk: SystemDisk,
            settle: settle(),
            destinations,
            replicator,
            servers,
            packs: PackIndex::load(games_dir),
            locks,
            scheduler: OnceLock::new(),
            ops: OnceLock::new(),
            runtime: Arc::new(OpsRuntime::new(&dirs.data_dir)),
        }))
    }

    /// The collaborators of one backup, restore or overview.
    pub fn deps(&self) -> Deps<'_> {
        Deps {
            gate: &self.gate,
            rcon: &self.rcon,
            events: self.events.as_ref(),
            disk: &self.disk,
            settle: &self.settle,
            config: self.config.as_ref(),
            env: &self.env,
        }
    }

    /// A server's replication slot: its name and its backup folder under the current backup root.
    pub fn slot(&self, name: &str) -> ServerSlot {
        ServerSlot {
            name: name.to_string(),
            backup_dir: self.config.root().join(server_dir_name(name)),
        }
    }

    /// The folder a server's backups are kept in.
    pub fn server_dir(&self, name: &str) -> PathBuf {
        self.slot(name).backup_dir
    }

    /// The server as the backup code sees it, or `None` when it is not in `servers.json`.
    pub async fn view(&self, name: &str) -> Option<ServerView> {
        server_view(&self.content, &self.packs, name).await
    }

    /// Takes a backup of a server (Node's `createBackup`). A made backup is copied to the offsite destinations in the
    /// background, as Node's finished-backup hook does.
    pub async fn create_backup(
        &self,
        name: &str,
        request: CreateRequest,
    ) -> Result<Created, BackupError> {
        let view = self.view(name).await.ok_or_else(not_found)?;
        let created = make_backup(&self.deps(), &view, request, Utc::now()).await?;
        if let Created::Made(made) = &created {
            self.replicate(name, &made.id);
        }
        Ok(created)
    }

    /// Puts a backup back over a server's folders (Node's `restoreBackup`). The caller holds the server's lock.
    pub async fn restore(
        &self,
        name: &str,
        request: RestoreRequest,
    ) -> Result<RestoreResult, BackupError> {
        let view = self.view(name).await.ok_or_else(not_found)?;
        restore_backup(
            &self.deps(),
            Arc::new(RealFiles),
            &view,
            request,
            Utc::now(),
        )
        .await
    }

    /// The payload of `GET .../backups` before the replication and destination fields are added.
    pub async fn overview(&self, name: &str) -> Result<Overview, BackupError> {
        let view = self.view(name).await.ok_or_else(not_found)?;
        Ok(backup_overview(&self.deps(), &view).await)
    }

    /// Copies a finished backup to every enabled destination, in the background.
    fn replicate(&self, name: &str, id: &str) {
        let replicator = self.replicator.clone();
        let slot = self.slot(name);
        let id = id.to_string();
        tokio::spawn(async move {
            replicator.replicate_backup(&slot, &id).await;
        });
    }

    /// Drops a deleted server from the per-server state of the scheduler and the metrics history.
    pub fn forget_server(&self, name: &str) {
        if let Some(scheduler) = self.scheduler.get() {
            super::scheduler_runtime::forget(scheduler, name);
        }
        if let Some(ops) = self.ops.get() {
            ops.forget_server(name);
        }
    }

    /// Starts what runs on its own: the partial-backup sweep (once, as Node does at start), and the server list kept in step
    /// with the content store.
    pub fn spawn_background(self: &Arc<Self>) {
        let root = self.config.root();
        tokio::task::spawn_blocking(move || {
            let removed = sweep_partial_backups(&root, SystemTime::now());
            if !removed.is_empty() {
                tracing::info!(count = removed.len(), "removed unfinished backups");
            }
        });

        let me = self.clone();
        tokio::spawn(async move {
            let mut changes = me.content.servers.subscribe();
            while !matches!(changes.recv().await, Err(RecvError::Closed)) {
                me.servers.refresh(&me.content).await;
            }
        });

        ops_runtime::start_ops_tasks(self);
        super::scheduler_runtime::start(self);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn the_not_found_error_is_a_404() {
        let err = not_found();
        assert_eq!((err.code, err.status), ("not_found", 404));
    }
}
