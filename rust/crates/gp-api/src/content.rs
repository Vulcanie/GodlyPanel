//! The content owner (ADR-013): with `GP_CONTENT_OWNER=rust` the daemon is the only writer of `servers.json`, and the Node app
//! reaches it through the internal `/internal/servers` routes. Without that flag none of this is built.
//!
//! Later S5 modules (the creation manager, the update service, the mod service) join [`ContentHost`] as further fields; the
//! routes take the host, so they do not change.

use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

use gp_core::paths::DataDirs;
use gp_install::servers_store::{Change, ServerStore, StoreError};
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

use crate::host::Feed;
use crate::state::AppState;

/// What the daemon holds for the content side.
pub struct ContentHost {
    /// The shared state: the proxy key the internal routes check, and the data folder.
    pub state: Arc<AppState>,
    /// The directories the content lives in.
    pub dirs: DataDirs,
    /// The single writer of `servers.json`.
    pub servers: Arc<ServerStore>,
    /// Where each change is announced (`servers.changed`), for the Node app. Shared with the process engine's feed when it runs.
    pub feed: Arc<Feed>,
    /// The process engine, when the daemon owns it too (`GP_PROCESS_OWNER=rust`). Set once at start-up.
    pub process: OnceLock<Arc<crate::host::ProcessHost>>,
    /// The Node app behind the proxy, for the routes that still forward to it. Set once at start-up.
    pub upstream: OnceLock<SocketAddr>,
    /// The ops owner, when the daemon has it (`GP_OPS_OWNER=rust`). The update flow's backups go through it. Set once at start-up.
    pub ops: OnceLock<Arc<crate::ops_routes::OpsHost>>,
    /// Where the auto-update rollout's alerts go besides the activity log (the update webhook), when the daemon owns the
    /// integrations (`GP_INTEGRATIONS_OWNER=rust`). Set once at start-up.
    pub alerts: OnceLock<UpdateAlerts>,
    /// The creation manager, shared by the creation routes and the panel's job polling. Set on first use by the routes.
    pub creation: OnceLock<gp_install::creation::CreationManager>,
}

/// Sends one rollout message to the update channel. Never waits for the post.
pub type UpdateAlerts = Arc<dyn Fn(String) + Send + Sync>;

impl ContentHost {
    /// Opens `servers.json` in the data folder (creating it when missing, as Node does) and builds the host around it.
    pub async fn open(
        state: Arc<AppState>,
        feed: Arc<Feed>,
    ) -> Result<Arc<ContentHost>, StoreError> {
        let dirs = state.dirs.clone();
        let servers = ServerStore::open(dirs.data_dir.join("servers.json")).await?;
        Ok(Self::new(state, dirs, servers, feed))
    }

    /// Builds the host from parts. Call [`ContentHost::spawn_background`] once it is in an `Arc`.
    pub fn new(
        state: Arc<AppState>,
        dirs: DataDirs,
        servers: ServerStore,
        feed: Arc<Feed>,
    ) -> Arc<ContentHost> {
        Arc::new(ContentHost {
            state,
            dirs,
            servers: Arc::new(servers),
            feed,
            process: OnceLock::new(),
            upstream: OnceLock::new(),
            ops: OnceLock::new(),
            alerts: OnceLock::new(),
            creation: OnceLock::new(),
        })
    }

    /// Forwards every store change to the feed as `{type: "servers.changed", change}`, in the shape Node's `onChange` listeners
    /// receive (`add`, `add-many`, `update`, `remove`).
    pub fn spawn_background(self: &Arc<Self>) {
        let mut changes = self.servers.subscribe();
        let host = self.clone();
        tokio::spawn(async move {
            loop {
                match changes.recv().await {
                    Ok(change) => host
                        .feed
                        .push(json!({ "type": "servers.changed", "change": change_json(&change) })),
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }
}

/// A store change as Node's serverStore emits it.
pub fn change_json(change: &Change) -> Value {
    match change {
        Change::Add { name } => json!({ "type": "add", "name": name }),
        Change::AddMany { count } => json!({ "type": "add-many", "count": count }),
        Change::Update {
            name,
            previous_name,
        } => {
            json!({ "type": "update", "name": name, "previousName": previous_name })
        }
        Change::Remove { name } => json!({ "type": "remove", "name": name }),
    }
}
