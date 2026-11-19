//! The loopback endpoint the Node app calls to run a game update (ADR-013): `POST /internal/servers/{name}/update`. It sits on
//! the internal listener behind the proxy key, next to the `/internal/servers` routes.
//!
//! The answer comes when the update is over: `{groupNames, logPath, restart, preUpdateBackupIds, backupSkipped}`, the fields
//! Node's update callers read. A refusal is `{error, code}`: 404 no such server, 400 no update configured, 409 busy, refused,
//! backup failed or cancelled, 500 otherwise.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use std::sync::{Mutex as StdMutex, MutexGuard, PoisonError};

use gp_install::steamcmd::CancelToken;
use gp_install::update::{
    update_group, BackupOutcome, EventSink, UpdateError, UpdateEvent, UpdateOptions, UpdateService,
};
use serde_json::{json, Value};
use tokio::sync::oneshot;

use super::services::{services, Services};
use crate::content::ContentHost;
use crate::internal::require_key_for;
use crate::routes::{error_response, json_body, json_response};

async fn require_key(State(host): State<Arc<ContentHost>>, req: Request, next: Next) -> Response {
    require_key_for(&host.state, req, next).await
}

/// The update routes, guarded by the proxy key. Merged on the loopback listener when the daemon owns content.
pub fn router(host: Arc<ContentHost>) -> Router {
    let _ = services(&host);
    Router::new()
        .route("/internal/servers/{name}/update", post(update_server))
        .route("/internal/servers/{name}/update/state", get(update_state))
        .layer(from_fn_with_state(host.clone(), require_key))
        .with_state(host)
}

async fn update_server(
    State(host): State<Arc<ContentHost>>,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let fields = json_body(&body);
    let flag = |key: &str| fields.get(key).and_then(Value::as_bool) == Some(true);
    let restart = flag("restart");
    let services = services(&host);
    let group = update_group(&host.servers.all().await, &server_value(&host, &name).await);
    let (tx, rx) = oneshot::channel::<Result<Value, Response>>();
    let started = Arc::new(StdMutex::new(Some(tx)));

    // The answer comes when SteamCMD is about to run (Node answers its update the same way, once the servers are stopped and
    // backed up). Everything after that runs in the background, and the update's own refusals before then are answered here.
    let sink_started = started.clone();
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
            if let Some(tx) = lock(&sink_started).take() {
                let _ = tx.send(Ok(started_answer(&sink_services, &sink_group, restart)));
            }
        }
        _ => {}
    });
    let opts = UpdateOptions {
        restart,
        backup: None,
        proceed_without_backup: flag("proceedWithoutBackup"),
        cancel: CancelToken::new(),
        events: Some(events),
    };
    let run = Arc::new(services.updater());
    tokio::spawn(async move {
        match run.update(&name, opts).await {
            Ok(report) => {
                // Restarted servers are health-checked in the background, as Node does.
                let _watch = UpdateService::spawn_health_watch(&run, &report);
            }
            Err(err) => {
                if let Some(tx) = lock(&started).take() {
                    let _ = tx.send(Err(refusal(&err)));
                }
            }
        }
    });
    match rx.await {
        Ok(Ok(value)) => json_response(200, &value),
        Ok(Err(res)) => res,
        Err(_) => error_response(
            500,
            "The update ended before it started.",
            Some("update_failed"),
        ),
    }
}

fn lock<T>(m: &StdMutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The server's entry as the store has it, or null.
async fn server_value(host: &ContentHost, name: &str) -> Value {
    host.servers.get(name).await.unwrap_or(Value::Null)
}

/// Whether an update of the server is still running: `{busy}`. Node keeps its own operation open until it is not.
async fn update_state(State(host): State<Arc<ContentHost>>, Path(name): Path<String>) -> Response {
    let busy = services(&host).ops.current(&name).is_some();
    json_response(200, &json!({ "busy": busy }))
}

/// The record Node's update callers read, as it stands when the update starts: the group, the newest log, and what the
/// backups of the group did.
fn started_answer(services: &Services, group: &[String], restart: bool) -> Value {
    let mut backup_ids = Vec::new();
    let mut skipped = Vec::new();
    for name in group {
        match services.backups.outcome_of(name) {
            Some(BackupOutcome::Taken(id)) => backup_ids.push(id),
            Some(BackupOutcome::Skipped(reason)) => {
                skipped.push(json!({ "name": name, "reason": reason }));
            }
            _ => {}
        }
    }
    json!({
        "groupNames": group,
        "logPath": newest_log(&services.update).unwrap_or_default(),
        "restart": restart,
        "preUpdateBackupIds": backup_ids,
        "backupSkipped": skipped,
    })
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

fn refusal(err: &UpdateError) -> Response {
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::StatusCode;
    use gp_core::paths::DataDirs;
    use gp_install::servers_store::ServerStore;
    use tower::ServiceExt;

    use crate::host::Feed;
    use crate::state::AppState;

    async fn host() -> (tempfile::TempDir, Arc<ContentHost>) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let dirs = DataDirs {
            data_dir: data.clone(),
            secrets_dir: dir.path().join("secrets"),
            ui_dir: None,
        };
        let state = Arc::new(AppState::open(dirs.clone()).unwrap());
        let servers = ServerStore::open(data.join("servers.json")).await.unwrap();
        (
            dir,
            ContentHost::new(state, dirs, servers, Arc::new(Feed::default())),
        )
    }

    #[tokio::test]
    async fn without_the_proxy_key_the_endpoint_does_not_exist() {
        let (_dir, host) = host().await;
        let app = router(host);
        let req = axum::http::Request::builder()
            .method("POST")
            .uri("/internal/servers/alpha/update")
            .body(Body::from("{}"))
            .unwrap();
        let res = app.oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn update_refusals_carry_their_status_and_code() {
        let res = refusal(&UpdateError::NotFound("alpha".into()));
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let res = refusal(&UpdateError::Cancelled);
        assert_eq!(res.status(), StatusCode::CONFLICT);
        let body = to_bytes(res.into_body(), 1 << 16).await.unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("\"code\":\"cancelled\""), "{text}");
    }
}
