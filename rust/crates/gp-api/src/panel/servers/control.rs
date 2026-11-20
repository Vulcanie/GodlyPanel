//! `POST /api/control/:serverName/:action` and `POST /api/control/:serverName/update/rollback` (Node's `routes/control.js`
//! and its `CONTROL_ACTIONS`). Start, stop and restart run on the process engine under the server's operation lock, as
//! Node's `runDetached` does: the answer comes at once and the rest (the wait for the server to come online or stop) carries
//! on in the background while the lock is held. The game updates and their rollback go through the content owner's update
//! service.
//!
//! The console command (`rcon`) and its command scope are in `console.rs`.

use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use gp_process::control::{Engine, ProcError};
use gp_process::entry::ServerEntry;
use gp_process::lifecycle::{
    start_and_wait, stop_and_wait, wait_until_online, wait_until_stopped, Waits,
};
use serde_json::{json, Map, Value};

use super::options::require;
use super::{lookup, poll_soon, ServersHost};
use crate::content_routes::creation::services::{services, Services};
use crate::routes::{error_response, json_body, json_response, Caller};
use gp_install::steamcmd::CancelToken;
use gp_install::update::{
    update_group, BackupOutcome, EventSink, UpdateError, UpdateEvent, UpdateOptions, UpdateService,
};
use tokio::sync::oneshot;

/// How long a start or stop waits for a running start to be cancelled before going ahead (Node's `waitUntilIdle`).
const IDLE_WAIT: Duration = Duration::from_secs(15);

/// How long the server's own settings stay in place after its launch (the game reads them as it starts).
const CONFIG_HOLD: Duration = Duration::from_secs(15);

/// The operation lock is taken; Node's `BusyError` answer.
fn busy(name: &str, op: &str) -> Response {
    error_response(
        409,
        &format!("{name} is busy ({op}). Try again when it has finished."),
        Some("server_busy"),
    )
}

/// An engine error as Node's route answers it: its status and message.
fn engine_error(err: ProcError) -> Response {
    error_response(err.status, &err.message, None)
}

/// The process engine's entry for the server, or the 404 Node's `router.param` gives.
#[allow(clippy::result_large_err)]
pub(super) fn entry_of(engine: &Engine, name: &str) -> Result<ServerEntry, Response> {
    engine
        .servers
        .get(name)
        .ok_or_else(|| error_response(404, "Server not found", None))
}

/// Node's `CONTROL_ACTIONS` permission check: console commands need `server.console`, updates `server.update`.
fn permission_of(action: &str) -> &'static str {
    match action {
        "rcon" => "server.console",
        "update" | "update-reboot" => "server.update",
        _ => "server.control",
    }
}

/// `POST /api/control/:serverName/:action`.
pub async fn act(
    State(host): State<Arc<ServersHost>>,
    caller: Caller,
    UrlPath((name, action)): UrlPath<(String, String)>,
    body: Bytes,
) -> Response {
    let identity = match caller.identity.clone() {
        Some(identity) => identity,
        None => return error_response(401, "Sign in required.", Some("unauthenticated")),
    };
    if let Err(refused) = lookup(&host, &name).await {
        return refused;
    }
    if let Err(refused) = require(&host, &identity, &name, permission_of(&action)) {
        return refused;
    }
    let body = json_body(&body);
    match action.as_str() {
        "rcon" => super::console::rcon(&host, &identity, &name, &body).await,
        "start" => start(&host, &name).await,
        "stop" => stop(&host, &name).await,
        "restart" => restart(&host, &name).await,
        "update" => update(&host, &name, false, &body).await,
        "update-reboot" => update(&host, &name, true, &body).await,
        _ => error_response(400, "Invalid action.", None),
    }
}

/// If a start is still being waited on, cancel that wait first, then wait for the lock to be free (Node's start and stop).
async fn cancel_starting(host: &ServersHost, name: &str) {
    let ops = &host.panel.process.engine.ops;
    if ops.current(name).as_deref() == Some("starting") {
        ops.cancel(name);
        ops.wait_until_idle(name, IDLE_WAIT).await;
    }
}

/// Node's `startNow`: refuse a server that is already running, start it, and wait for it to come online in the background.
async fn start(host: &ServersHost, name: &str) -> Response {
    cancel_starting(host, name).await;
    let engine = host.panel.process.engine.clone();
    let entry = match entry_of(&engine, name) {
        Ok(entry) => entry,
        Err(refused) => return refused,
    };
    let guard = match engine.ops.try_acquire(name, "starting") {
        Ok(guard) => guard,
        Err(err) => return busy(&err.name, &err.op),
    };
    let poller = host.panel.process.poller.clone();
    let online = poller.status(name).is_some_and(|s| s.online);
    if online && engine.find_processes(&entry).await.owned_running() {
        return error_response(409, &format!("{name} is already running."), None);
    }
    host.panel.process.supervisor.reset_recovery(name);
    // A server with settings of its own gets them put where the game reads them first (Node's applyServerConfig). The hold
    // stays for a while after the launch, as the game reads its files when it starts.
    let record = host
        .panel
        .content
        .servers
        .get(name)
        .await
        .unwrap_or(Value::Null);
    let hold = match super::cfg::apply_server_config(&record).await {
        Ok(hold) => hold,
        Err(err) => return error_response(500, &err.to_string(), None),
    };
    let outcome = match engine.start(&entry).await {
        Ok(outcome) => outcome,
        Err(err) => return engine_error(err),
    };
    let answer = json!({ "success": outcome.success, "message": outcome.message });
    tokio::spawn(async move {
        tokio::time::sleep(CONFIG_HOLD).await;
        drop(hold);
    });
    tokio::spawn(async move {
        let waits = Waits::default();
        let guard = guard;
        wait_until_online(&engine, &poller, &entry, &waits, &|| guard.is_cancelled()).await;
    });
    poll_soon(host);
    json_response(200, &answer)
}

/// Node's `stopNow`: stop the program, and wait until it has really gone in the background.
async fn stop(host: &ServersHost, name: &str) -> Response {
    cancel_starting(host, name).await;
    let engine = host.panel.process.engine.clone();
    let entry = match entry_of(&engine, name) {
        Ok(entry) => entry,
        Err(refused) => return refused,
    };
    let guard = match engine.ops.try_acquire(name, "stopping") {
        Ok(guard) => guard,
        Err(err) => return busy(&err.name, &err.op),
    };
    let outcome = match engine.stop(&entry).await {
        Ok(outcome) => outcome,
        Err(err) => return engine_error(err),
    };
    let answer = json!({ "success": outcome.success, "message": outcome.message });
    tokio::spawn(async move {
        let waits = Waits::default();
        let _guard = guard;
        wait_until_stopped(&engine, &entry, waits.stop_timeout, waits.every).await;
    });
    poll_soon(host);
    json_response(200, &answer)
}

/// Node's `restart`: answer at once, then stop, wait until it has gone, and start it again under the lock.
async fn restart(host: &ServersHost, name: &str) -> Response {
    let engine = host.panel.process.engine.clone();
    let entry = match entry_of(&engine, name) {
        Ok(entry) => entry,
        Err(refused) => return refused,
    };
    let guard = match engine.ops.try_acquire(name, "restarting") {
        Ok(guard) => guard,
        Err(err) => return busy(&err.name, &err.op),
    };
    let poller = host.panel.process.poller.clone();
    let online = poller.status(name).is_some_and(|s| s.online);
    if !(online && engine.find_processes(&entry).await.owned_running()) {
        return error_response(
            409,
            &format!("{name} isn't running, so there is nothing to restart. Use Start."),
            None,
        );
    }
    host.panel.process.supervisor.reset_recovery(name);
    let answer = json!({ "success": true, "message": format!("{name} is restarting...") });
    tokio::spawn(async move {
        let waits = Waits::default();
        let guard = guard;
        let cancelled = || guard.is_cancelled();
        if stop_and_wait(&engine, &poller, &entry, &waits)
            .await
            .is_ok()
        {
            if let Err(err) = start_and_wait(&engine, &poller, &entry, &waits, &cancelled).await {
                tracing::warn!(error = %err.message, "restart: the start failed");
            }
        }
    });
    poll_soon(host);
    json_response(200, &answer)
}

/// What the update settled before SteamCMD started: the group, the servers backed up, and the newest log (Node's `updateServer`
/// record, which `describeUpdate` reads).
struct Started {
    group: Vec<String>,
    backed_up: bool,
    log_path: String,
}

/// The record of a started update, as it stands when the update reaches SteamCMD (the content owner's loopback answer does the same).
fn started_of(services: &Services, group: &[String]) -> Started {
    let backed_up = group.iter().any(|name| {
        matches!(
            services.backups.outcome_of(name),
            Some(BackupOutcome::Taken(_))
        )
    });
    Started {
        group: group.to_vec(),
        backed_up,
        log_path: newest_log(&services.update).unwrap_or_default(),
    }
}

/// The newest file in the update logs folder: the log of the update that has just started.
fn newest_log(service: &UpdateService) -> Option<String> {
    std::fs::read_dir(&service.paths().logs_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path.display().to_string())
}

/// Node's `describeUpdate`: the message names the group, says whether a backup was taken, and ends with the log path.
fn describe_update(name: &str, started: &Started, restart: bool) -> String {
    let who = if started.group.len() > 1 {
        format!("{} (shared install)", started.group.join(", "))
    } else {
        name.to_string()
    };
    let reboot = if restart { " + reboot" } else { "" };
    let afterward = if restart {
        "they'll start back up automatically once the update finishes"
    } else {
        "left stopped when it's done"
    };
    let backed_up = if started.backed_up {
        " Backed up first."
    } else {
        ""
    };
    format!(
        "Update{reboot} started for {who}.{backed_up} This can take several minutes; {afterward}. Log: {}",
        started.log_path
    )
}

/// The refusal the update gives before it started, with the status and code Node's routes answer with.
fn update_refusal(err: &UpdateError) -> Response {
    let status = match err {
        UpdateError::NotFound(_) => 404,
        UpdateError::NotConfigured(_) => 400,
        UpdateError::Busy(_)
        | UpdateError::Refused(_)
        | UpdateError::BackupFailed { .. }
        | UpdateError::Cancelled => 409,
        _ => 500,
    };
    error_response(status, &err.to_string(), Some(err.code()))
}

/// Node's `update` and `update-reboot`. Like Node's `updateServer`, the answer comes once the update has got as far as SteamCMD:
/// the servers are stopped, the pre-update backups are taken and any refusal of those (busy, a failed backup without
/// `proceedWithoutBackup`, a stop that timed out) is answered here. SteamCMD and the restart run on in the background, and the
/// answer names the log they write. A refusal found after the answer is only logged.
async fn update(
    host: &ServersHost,
    name: &str,
    restart: bool,
    body: &Map<String, Value>,
) -> Response {
    if let Some(op) = host.panel.process.engine.ops.current(name) {
        return busy(name, &op);
    }
    let content = host.panel.content.clone();
    let Some(record) = content.servers.get(name).await else {
        return error_response(404, "Server not found", None);
    };
    let all = content.servers.all().await;
    let group = update_group(&all, &record);
    let services = services(&content);

    // The answer, taken once by whichever comes first: the update reaching SteamCMD, or its refusal.
    let (tx, rx) = oneshot::channel::<Result<Started, Response>>();
    let answer = Arc::new(StdMutex::new(Some(tx)));
    let sink_answer = answer.clone();
    let sink_services = services.clone();
    let sink_group = group.clone();
    let events: EventSink = Arc::new(move |event: &UpdateEvent| match event {
        UpdateEvent::Phase {
            server,
            phase: "stopping",
        } => sink_services.backups.forget(server),
        UpdateEvent::Phase {
            phase: "updating", ..
        } => {
            if let Some(tx) = take_answer(&sink_answer) {
                let _ = tx.send(Ok(started_of(&sink_services, &sink_group)));
            }
        }
        _ => {}
    });
    let options = UpdateOptions {
        restart,
        backup: None,
        proceed_without_backup: body.get("proceedWithoutBackup") == Some(&Value::Bool(true)),
        cancel: CancelToken::new(),
        events: Some(events),
    };
    let run = Arc::new(services.updater());
    let owned = name.to_string();
    tokio::spawn(async move {
        match run.update(&owned, options).await {
            // Restarted servers are health-checked in the background, as Node does.
            Ok(report) => {
                let _watch = UpdateService::spawn_health_watch(&run, &report);
            }
            Err(err) => {
                if let Some(tx) = take_answer(&answer) {
                    let _ = tx.send(Err(update_refusal(&err)));
                } else {
                    tracing::warn!(server = %owned, code = err.code(), "the game update did not finish");
                }
            }
        }
    });

    match rx.await {
        Ok(Ok(started)) => {
            poll_soon(host);
            let message = describe_update(name, &started, restart);
            json_response(200, &json!({ "success": true, "message": message }))
        }
        Ok(Err(refused)) => refused,
        Err(_) => error_response(
            500,
            "The update ended before it started.",
            Some("update_failed"),
        ),
    }
}

/// Takes the one-shot answer out of its slot, if it has not been given yet.
fn take_answer(
    slot: &StdMutex<Option<oneshot::Sender<Result<Started, Response>>>>,
) -> Option<oneshot::Sender<Result<Started, Response>>> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).take()
}

/// `POST /api/control/:serverName/update/rollback`: puts the save files back to the backup taken before the newest update.
pub async fn rollback(
    State(host): State<Arc<ServersHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    body: Bytes,
) -> Response {
    let identity = match caller.identity.clone() {
        Some(identity) => identity,
        None => return error_response(401, "Sign in required.", Some("unauthenticated")),
    };
    if let Err(refused) = lookup(&host, &name).await {
        return refused;
    }
    if let Err(refused) = require(&host, &identity, &name, "server.update") {
        return refused;
    }
    let restart = json_body(&body).get("restart") == Some(&Value::Bool(true));
    let service = services(&host.panel.content).update.clone();
    match service.rollback(&name, restart).await {
        Ok(report) => json_response(
            202,
            &json!({
                "started": true,
                "backupId": report.backup_id,
                "restarted": report.restarted,
                "binariesRolledBack": report.binaries_rolled_back,
                "warnings": report.warnings,
            }),
        ),
        Err(err) => {
            let status = match &err {
                gp_install::update::UpdateError::Refused(_)
                | gp_install::update::UpdateError::Busy(_) => 409,
                gp_install::update::UpdateError::NotFound(_) => 404,
                _ => 500,
            };
            error_response(status, &err.to_string(), Some(err.code()))
        }
    }
}

/// `GET /api/control/:serverName/update/status`: the newest game updates of a server (newest first, five at most), the newest
/// record on its own, the health timeout in use, and whether the newest update can be rolled back.
pub async fn update_status(
    State(host): State<Arc<ServersHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let identity = match caller.identity.clone() {
        Some(identity) => identity,
        None => return error_response(401, "Sign in required.", Some("unauthenticated")),
    };
    if let Err(refused) = lookup(&host, &name).await {
        return refused;
    }
    if let Err(refused) = require(&host, &identity, &name, "server.update") {
        return refused;
    }
    let content = host.panel.content.clone();
    let service = services(&content).update.clone();
    let history = service.history_list(&name);
    let latest = history.last().cloned().unwrap_or(Value::Null);
    let newest_first: Vec<Value> = history.iter().rev().take(5).cloned().collect();
    let rollback = service.rollback_state(&name).await;
    let config = crate::content_routes::creation::services::config_of(&content.dirs);
    let health = config
        .pointer("/gameUpdates/healthTimeoutMin")
        .and_then(Value::as_u64)
        .unwrap_or(10);
    json_response(
        200,
        &json!({
            "history": newest_first,
            "latest": latest,
            "healthTimeoutMin": health,
            "rollback": {
                "available": rollback.available,
                "reason": rollback.reason,
                "backupId": rollback.backup_id,
            },
        }),
    )
}
