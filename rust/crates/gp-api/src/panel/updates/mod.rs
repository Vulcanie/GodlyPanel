//! Panel area: panel updates (ADR-017, ADR-016 item 5). Ported from Node's `routes/updates.js`, `services/panelUpdate.js` (check,
//! download), `services/selfUpdate.js` (install, unpack and check, hand-over) and the shell channel (`shellChannel.js`).
//!
//! Five routes, all for administrators: the status (with the download and install state), check, download, install, and the
//! dismissal of the last update's note. The check runs every six hours when the setting is on (and once a minute after start).
//! The install downloads the release's zip, checks it against the signed manifest, unpacks it with the zip-level checks, and
//! asks the desktop shell over the stdio channel to swap it in and restart.

pub mod shell_channel;

mod check;
mod download;
mod install;
mod release;
mod unpack;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::extract::State;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use gp_process::activity::{Activity, ActivityEvent, Level};
use serde_json::{json, Map, Value};

use super::PanelHost;
use crate::hub::Audience;
use crate::ops_routes::adapters::activity_listener;
use crate::routes::{error_response, json_response, require_admin, Caller};

pub use shell_channel::ShellChannel;

/// Node's `CHECK_EVERY`: six hours between checks while the setting is on.
const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
/// The first check after start-up waits this long, as Node's does.
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(60);

/// A refusal: the status and the message the route answers with (Node's errors with a `status`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub status: u16,
    pub message: String,
}

fn refuse(status: u16, message: impl Into<String>) -> Refused {
    Refused {
        status,
        message: message.into(),
    }
}

/// What the area keeps while the daemon runs. Shared with the panel through [`PanelHost::provide`].
pub struct UpdatesHost {
    pub(super) panel: Arc<PanelHost>,
    pub(super) activity: Activity,
    pub(super) shell: Arc<ShellChannel>,
    /// The data folder (`paths.dataDir` in Node).
    pub(super) data: PathBuf,
    /// The last check: `checkedAt`, `latest`, `error`, `notifiedVersion` (Node's `state` in `panelUpdate.js`).
    pub(super) check: Mutex<Map<String, Value>>,
    /// The download in progress or the last one: `null` until one has been started.
    pub(super) download: Mutex<Option<Map<String, Value>>>,
    /// The install, from `{phase: "idle"}` on.
    pub(super) install: Mutex<Map<String, Value>>,
    /// The note about the last update, as the update script left it (`remembered` in `selfUpdate.js`).
    pub(super) remembered: Mutex<Map<String, Value>>,
    /// The hand-over timer, while the desktop app is expected to take over.
    pub(super) handover: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Whether the install folder was writable, probed at most once a minute.
    pub(super) writable: Mutex<Option<(std::time::Instant, bool)>>,
}

impl UpdatesHost {
    fn new(panel: Arc<PanelHost>, shell: Arc<ShellChannel>) -> UpdatesHost {
        let data = panel.state.dirs.data_dir.clone();
        let log = data.join("state").join("activity.jsonl");
        let activity = Activity::new(log, Some(activity_listener(panel.process.clone())));
        UpdatesHost {
            panel,
            activity,
            shell,
            data,
            check: Mutex::new(default_check_state()),
            download: Mutex::new(None),
            install: Mutex::new(initial_install()),
            remembered: Mutex::new(initial_remembered()),
            handover: Mutex::new(None),
            writable: Mutex::new(None),
        }
    }

    pub(super) fn updates_dir(&self) -> PathBuf {
        self.data.join("updates")
    }

    pub(super) fn state_file(&self, name: &str) -> PathBuf {
        self.data.join("state").join(name)
    }

    /// Writes one line to the activity log (Node's `logActivity`).
    pub(super) fn log(&self, kind: &str, level: Level, message: String, data: Option<Value>) {
        self.activity.log(ActivityEvent {
            kind: kind.to_owned(),
            server: None,
            level,
            message,
            data,
        });
    }

    /// Sends a live update to the administrators' streams (Node's `broadcastSseEvent(..., c => c.role === "admin")`).
    pub(super) fn broadcast_admin(&self, payload: &Value) {
        self.panel
            .process
            .hub
            .broadcast(payload, &Audience::Admin, &self.panel.state.roles());
    }

    /// Locks a state cell, taking the value over if an earlier holder panicked (the cells hold plain data).
    pub(super) fn cell<'a, T>(&self, cell: &'a Mutex<T>) -> MutexGuard<'a, T> {
        match cell.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }
}

fn default_check_state() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("checkedAt".into(), Value::Null);
    m.insert("latest".into(), Value::Null);
    m.insert("error".into(), Value::Null);
    m.insert("notifiedVersion".into(), Value::Null);
    m
}

fn initial_install() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("phase".into(), json!("idle"));
    m
}

fn initial_remembered() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("lastUpdate".into(), Value::Null);
    m
}

/// The area's host, made once and shared (the routes and `start` both need it).
fn shared_host(panel: &Arc<PanelHost>) -> Arc<UpdatesHost> {
    if let Some(host) = panel.get::<UpdatesHost>() {
        return host;
    }
    let shell = shared_shell(panel);
    let host = Arc::new(UpdatesHost::new(panel.clone(), shell));
    panel.provide(host.clone());
    host
}

/// The shell channel, made once from the environment and shared.
fn shared_shell(panel: &Arc<PanelHost>) -> Arc<ShellChannel> {
    if let Some(shell) = panel.get::<ShellChannel>() {
        return shell;
    }
    let shell = Arc::new(ShellChannel::from_env());
    panel.provide(shell.clone());
    shell
}

/// The routes of this area, merged in front of the 404.
pub fn routes(host: Arc<PanelHost>) -> Router {
    let updates = shared_host(&host);
    Router::new()
        .route("/api/updates/panel", get(show))
        .route("/api/updates/panel/check", post(check_now))
        .route("/api/updates/panel/download", post(download_now))
        .route("/api/updates/panel/install", post(install_now))
        .route(
            "/api/updates/panel/update-result/dismiss",
            post(dismiss_result),
        )
        .with_state(updates)
}

/// Background work of this area; called once when the panel owner starts. Reads the saved state and the update script's note,
/// listens to the desktop shell, says this version is up (the update script waits for that), and checks for updates on a timer.
pub fn start(host: &Arc<PanelHost>) {
    let updates = shared_host(host);
    updates.load_state();
    updates.read_outcome();
    let listener = updates.clone();
    updates.shell.on(Arc::new(move |message: &Value| {
        listener.on_shell_message(message);
    }));
    updates.mark_healthy();
    let timer = updates.clone();
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_AFTER).await;
        loop {
            if timer.checking_enabled() {
                let _ = timer.check_now().await;
            }
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

#[allow(clippy::result_large_err)]
fn admin(caller: &Caller) -> Result<(), Response> {
    require_admin(caller).map(|_| ())
}

/// `GET /api/updates/panel`.
async fn show(State(updates): State<Arc<UpdatesHost>>, caller: Caller) -> Response {
    if let Err(refused) = admin(&caller) {
        return refused;
    }
    let status = updates.update_status();
    json_response(200, &updates.with_details(status))
}

/// `POST /api/updates/panel/check`.
async fn check_now(State(updates): State<Arc<UpdatesHost>>, caller: Caller) -> Response {
    if let Err(refused) = admin(&caller) {
        return refused;
    }
    let status = updates.check_now().await;
    json_response(200, &updates.with_details(status))
}

/// `POST /api/updates/panel/download`: starts the download and answers at once; progress is on the live stream and on GET.
async fn download_now(State(updates): State<Arc<UpdatesHost>>, caller: Caller) -> Response {
    if let Err(refused) = admin(&caller) {
        return refused;
    }
    match updates.start_download().await {
        Ok(state) => json_response(202, &state),
        Err(refused) => error_response(refused.status, &refused.message, None),
    }
}

/// `POST /api/updates/panel/install`: "Update now". Answers at once; the panel goes away a little later, and comes back as
/// the new version (or as the old one, with a note, if the new one did not start).
async fn install_now(State(updates): State<Arc<UpdatesHost>>, caller: Caller) -> Response {
    if let Err(refused) = admin(&caller) {
        return refused;
    }
    // Node refuses requests that came through the public listener; that listener is not part of this area yet, so its
    // requests will need to be marked there and passed on here.
    match updates.start_install(false) {
        Ok(state) => json_response(202, &state),
        Err(refused) => error_response(refused.status, &refused.message, None),
    }
}

/// `POST /api/updates/panel/update-result/dismiss`: the note about the last update, once it has been read.
async fn dismiss_result(State(updates): State<Arc<UpdatesHost>>, caller: Caller) -> Response {
    if let Err(refused) = admin(&caller) {
        return refused;
    }
    updates.dismiss();
    json_response(200, &json!({"success": true}))
}
