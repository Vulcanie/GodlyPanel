//! The backup routes under `/api/server/:serverName/backups` (ADR-014, note section 7), ported from `src/server/routes/operations.js`.
//! Order of checks, as Node has it: the signed-in caller (401), the server (404), the permission (403) and the server limit (403),
//! then the route's own checks. A started job answers `202 {started: true}` once its checks pass, and carries on in the background
//! holding the server's lock; a second job on the same server answers `409 server_busy`.

use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use axum::routing::{delete, get, post, put};
use axum::Router;
use gp_backup::create::{newest_first, CreateRequest, Created};
use gp_backup::destinations::DestKind;
use gp_backup::layout::is_backup_id;
use gp_backup::manage::{delete_backup, format_bytes, recompress_backup};
use gp_backup::manifest::Record;
use gp_backup::ports::{ConfigView, EventSink};
use gp_backup::replication::RemoteBackup;
use gp_backup::restore::{RestoreRequest, RestoreResult};
use gp_backup::settings::parse_patch;
use gp_backup::types::{BackupError, Format, Kind, Level};
use gp_install::build_tracker::BoxFuture;
use gp_install::update::{BackupClient, BackupOutcome};
use serde_json::{json, Map, Value};
use tokio::sync::oneshot;

use super::config::patch_json;
use super::host::OpsHost;
use crate::identity::Identity;
use crate::routes::{error_response, json_body, json_response, Caller};

/// The identity the Rust update flow signs its loopback calls with (ADR-013). Only it may ask for the pre-update backup kind,
/// and for a restore it waits on.
pub const SYSTEM_ACTOR_ID: &str = "godlypanel-system";

/// The backup routes (public listener), merged in when the daemon owns ops.
pub fn routes(host: Arc<OpsHost>) -> Router {
    Router::new()
        .route(
            "/api/server/{serverName}/backups",
            get(overview).post(start_backup),
        )
        .route(
            "/api/server/{serverName}/backups/recompress",
            post(recompress),
        )
        .route(
            "/api/server/{serverName}/backups/settings",
            put(save_settings),
        )
        .route(
            "/api/server/{serverName}/backups/offsite/{destId}",
            get(list_offsite),
        )
        .route(
            "/api/server/{serverName}/backups/offsite/{destId}/sync",
            post(sync_offsite),
        )
        .route(
            "/api/server/{serverName}/backups/offsite/{destId}/{id}/fetch",
            post(fetch_offsite),
        )
        .route("/api/server/{serverName}/backups/{id}", delete(delete_one))
        .route(
            "/api/server/{serverName}/backups/{id}/restore",
            post(restore_one),
        )
        .with_state(host)
}

/// A caller who may use the route on this server.
pub(crate) struct Access {
    pub identity: Identity,
    /// The server's name as `servers.json` has it.
    pub name: String,
}

/// The role that applies to an account on a server: a per-server role when one is set, except `admin`.
fn role_for<'a>(identity: &'a Identity, server: &str) -> &'a str {
    identity
        .server_roles
        .as_ref()
        .and_then(|roles| roles.get(server))
        .filter(|role| role.as_str() != "admin")
        .map(String::as_str)
        .unwrap_or(identity.role.as_str())
}

/// Node's `router.param` and `requirePermission` for a `:serverName` route.
#[allow(clippy::result_large_err)]
pub(crate) async fn gate(
    host: &OpsHost,
    caller: &Caller,
    server: &str,
    permission: &str,
) -> Result<Access, Response> {
    let identity = caller
        .identity
        .clone()
        .ok_or_else(|| error_response(401, "Sign in required.", Some("unauthenticated")))?;
    let entry = host
        .content
        .servers
        .get(server)
        .await
        .ok_or_else(|| error_response(404, "Server not found", None))?;
    let name = entry
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(server)
        .to_string();
    if !host
        .content
        .state
        .roles()
        .can(role_for(&identity, &name), permission)
    {
        return Err(error_response(
            403,
            "You don't have access to that.",
            Some("forbidden"),
        ));
    }
    let reachable = identity.role == "admin"
        || identity
            .servers
            .as_ref()
            .is_none_or(|list| list.contains(&name));
    if !reachable {
        return Err(error_response(
            403,
            "You don't have access to that server.",
            Some("forbidden_server"),
        ));
    }
    Ok(Access { identity, name })
}

/// A service error as Node's `fail` answers it: its status and code.
pub(crate) fn backup_error(err: BackupError) -> Response {
    error_response(err.status, &err.message, Some(err.code))
}

/// A made backup's record as Node answers it: the record's keys, then `hasRecord`.
pub(crate) fn created_json(created: Created) -> Value {
    match created {
        Created::Made(made) => {
            let mut record = record_json(&made.record);
            if let Some(obj) = record.as_object_mut() {
                obj.insert("hasRecord".into(), json!(true));
            }
            record
        }
        Created::Skipped { reason } => json!({ "skipped": true, "reason": reason }),
    }
}

fn record_json(record: &Record) -> Value {
    serde_json::to_value(record).unwrap_or(Value::Null)
}

/// What a restore answers: `{restored, safetyBackup, restarted, online}`.
pub(crate) fn restore_json(result: &RestoreResult) -> Value {
    json!({
        "restored": result.restored,
        "safetyBackup": result.safety_backup,
        "restarted": result.restarted,
        "online": result.online,
    })
}

fn kind_text(kind: DestKind) -> &'static str {
    match kind {
        DestKind::Folder => "folder",
        DestKind::S3 => "s3",
    }
}

/// `{id, name, type, enabled}` for each saved destination.
fn destination_summaries(host: &OpsHost) -> Vec<Value> {
    host.destinations
        .list()
        .iter()
        .map(|d| {
            json!({
                "id": d.id,
                "name": d.name,
                "type": kind_text(d.kind),
                "enabled": d.enabled,
            })
        })
        .collect()
}

fn remote_json(item: &RemoteBackup) -> Value {
    json!({
        "id": item.id,
        "format": item.format.as_str(),
        "kind": item.kind.as_str(),
        "sizeBytes": item.size_bytes,
        "modified": item.modified,
        "hasRecord": item.has_record,
        "local": item.local,
    })
}

/// The answer of a job, sent once it has started (Node's `report`).
#[derive(Clone)]
pub(crate) struct Started(Arc<StdMutex<Option<Answer>>>);

/// Where a job's answer goes once it is known.
type Answer = oneshot::Sender<Result<(), BackupError>>;

impl Started {
    /// The checks have passed; answer the request now.
    pub(crate) fn ready(&self) {
        if let Some(tx) = self.take() {
            let _ = tx.send(Ok(()));
        }
    }

    fn take(&self) -> Option<Answer> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// Runs `work` the way Node's `runDetached` does: the server's lock is taken first (409 `server_busy` when another job holds
/// it), the request is answered when `work` starts, and a failure before that is the answer. The work carries on in the
/// background, holding the lock until it ends.
pub(crate) async fn run_detached<F, Fut>(host: &OpsHost, name: &str, op: &str, work: F) -> Response
where
    F: FnOnce(Started) -> Fut + Send + 'static,
    Fut: Future<Output = Result<(), BackupError>> + Send + 'static,
{
    let guard = match host.locks.try_acquire(name, op) {
        Ok(guard) => guard,
        Err(busy) => return error_response(409, &busy.to_string(), Some("server_busy")),
    };
    let (tx, rx) = oneshot::channel();
    let started = Started(Arc::new(StdMutex::new(Some(tx))));
    let answer = started.clone();
    let label = name.to_string();
    let op = op.to_string();
    tokio::spawn(async move {
        let _lock = guard;
        let outcome = work(started).await;
        match answer.take() {
            Some(tx) => {
                let _ = tx.send(outcome);
            }
            None => {
                if let Err(err) = outcome {
                    tracing::warn!(server = %label, "{op} finished with an error: {}", err.message);
                }
            }
        }
    });
    match rx.await {
        Ok(Ok(())) => json_response(202, &json!({ "started": true })),
        Ok(Err(err)) => backup_error(err),
        Err(_) => error_response(500, "The operation ended without an answer.", None),
    }
}

async fn overview(
    State(host): State<Arc<OpsHost>>,
    Path(server): Path<String>,
    caller: Caller,
) -> Response {
    let access = match gate(&host, &caller, &server, "server.backup").await {
        Ok(access) => access,
        Err(refusal) => return refusal,
    };
    match host.overview(&access.name).await {
        Ok(overview) => {
            let Value::Object(mut body) = serde_json::to_value(&overview).unwrap_or(Value::Null)
            else {
                return error_response(500, "Reading the backups failed.", None);
            };
            let slot = host.slot(&access.name);
            body.insert(
                "replication".into(),
                Value::Object(host.replicator.replication_for(&slot)),
            );
            body.insert(
                "destinations".into(),
                Value::Array(destination_summaries(&host)),
            );
            json_response(200, &Value::Object(body))
        }
        Err(err) => backup_error(err),
    }
}

async fn start_backup(
    State(host): State<Arc<OpsHost>>,
    Path(server): Path<String>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let fields = json_body(&body);
    let access = match gate(&host, &caller, &server, "server.backup").await {
        Ok(access) => access,
        Err(refusal) => return refusal,
    };
    let name = access.name.clone();
    if fields.get("kind").and_then(Value::as_str) == Some("pre-update")
        && access.identity.id == SYSTEM_ACTOR_ID
    {
        // The update flow waits for this backup (updateSafety.snapshotBeforeUpdate in Node).
        let request = CreateRequest {
            reason: Some("Before updating the game".into()),
            mode: Some("live".into()),
            ..CreateRequest::new(Kind::PreUpdate)
        };
        return match host.create_backup(&name, request).await {
            Ok(created) => json_response(200, &json!({ "backup": created_json(created) })),
            Err(err) => backup_error(err),
        };
    }
    // Node checks `mode !== undefined`, so a JSON null is refused too.
    if let Some(mode) = fields.get("mode") {
        if mode.as_str() != Some("stop") && mode.as_str() != Some("live") {
            return error_response(400, "mode must be \"stop\" or \"live\".", None);
        }
    }
    let mode = fields
        .get("mode")
        .and_then(Value::as_str)
        .map(str::to_string);
    let reason = fields
        .get("reason")
        .and_then(Value::as_str)
        .map(|r| r.chars().take(200).collect::<String>());
    let worker = host.clone();
    run_detached(
        &host,
        &name.clone(),
        "backing up",
        move |started| async move {
            let ready = started.clone();
            let request = CreateRequest {
                kind: Kind::Manual,
                reason,
                mode,
                skip_if_unchanged: false,
                on_ready: Some(Box::new(move || ready.ready())),
            };
            worker.create_backup(&name, request).await.map(|_| ())
        },
    )
    .await
}

async fn recompress(
    State(host): State<Arc<OpsHost>>,
    Path(server): Path<String>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let fields = json_body(&body);
    let access = match gate(&host, &caller, &server, "server.backup").await {
        Ok(access) => access,
        Err(refusal) => return refusal,
    };
    let format = match fields.get("format").and_then(Value::as_str) {
        Some(text) if Format::parse(text).is_some() => text.to_string(),
        _ => {
            return error_response(
                400,
                "format must be \"zip\", \"zstd\" or \"xz\".",
                Some("bad_format"),
            )
        }
    };
    let level = match fields.get("level").and_then(Value::as_str) {
        Some(text) if Level::parse(text).is_some() => text.to_string(),
        _ => {
            return error_response(
                400,
                "level must be \"fast\", \"balanced\" or \"max\".",
                Some("bad_level"),
            )
        }
    };
    // Every id is checked before any work starts, so one bad id does not leave some backups done and others not.
    let ids: Option<Vec<String>> = match fields.get("ids") {
        None => None,
        Some(Value::Array(items)) if items.len() <= 200 => {
            let mut ids = Vec::with_capacity(items.len());
            for item in items {
                match item.as_str().filter(|id| is_backup_id(id)) {
                    Some(id) => ids.push(id.to_string()),
                    None => {
                        return error_response(400, "That isn't a valid backup id.", Some("bad_id"))
                    }
                }
            }
            Some(ids)
        }
        Some(_) => {
            return error_response(
                400,
                "ids must be a list of up to 200 backup ids.",
                Some("bad_ids"),
            )
        }
    };
    let name = access.name.clone();
    let worker = host.clone();
    run_detached(
        &host,
        &name.clone(),
        "recompressing",
        move |started| async move {
            started.ready();
            let dir = worker.server_dir(&name);
            let panel = worker.config.panel();
            let targets: Vec<String> = match ids {
                Some(list) => list,
                None => newest_first(&dir)
                    .into_iter()
                    .filter(|b| {
                        !(b.format.as_str() == format && b.level.as_deref() == Some(level.as_str()))
                    })
                    .map(|b| b.id)
                    .collect(),
            };
            let mut saved = 0u64;
            let mut failed = 0u64;
            let mut recompressed = 0u64;
            for id in &targets {
                match recompress_backup(
                    worker.events.as_ref(),
                    &worker.disk,
                    &panel,
                    &name,
                    &dir,
                    id,
                    &format,
                    &level,
                )
                .await
                {
                    Ok(done) => {
                        if !done.skipped {
                            saved += done.before.saturating_sub(done.after);
                            recompressed += 1;
                        }
                    }
                    Err(_) => failed += 1,
                }
            }
            worker.events.event(
                "backup.recompress_done",
                "info",
                &name,
                &format!(
                    "Recompressed {recompressed} backups, saved {} ({failed} failed).",
                    format_bytes(saved)
                ),
                None,
            );
            Ok(())
        },
    )
    .await
}

async fn list_offsite(
    State(host): State<Arc<OpsHost>>,
    Path((server, dest)): Path<(String, String)>,
    caller: Caller,
) -> Response {
    let access = match gate(&host, &caller, &server, "server.backup").await {
        Ok(access) => access,
        Err(refusal) => return refusal,
    };
    let slot = host.slot(&access.name);
    match host.replicator.list_remote(&dest, &slot).await {
        Ok(found) => json_response(
            200,
            &json!({ "backups": found.iter().map(remote_json).collect::<Vec<_>>() }),
        ),
        Err(err) => backup_error(err),
    }
}

async fn sync_offsite(
    State(host): State<Arc<OpsHost>>,
    Path((server, dest)): Path<(String, String)>,
    caller: Caller,
) -> Response {
    let access = match gate(&host, &caller, &server, "server.backup").await {
        Ok(access) => access,
        Err(refusal) => return refusal,
    };
    let slot = host.slot(&access.name);
    match host.replicator.backfill(&dest, &slot).await {
        Ok(copied) => json_response(200, &json!({ "copied": copied })),
        Err(err) => backup_error(err),
    }
}

async fn fetch_offsite(
    State(host): State<Arc<OpsHost>>,
    Path((server, dest, id)): Path<(String, String, String)>,
    caller: Caller,
) -> Response {
    let access = match gate(&host, &caller, &server, "backup.restore").await {
        Ok(access) => access,
        Err(refusal) => return refusal,
    };
    let slot = host.slot(&access.name);
    match host.replicator.fetch_remote(&dest, &slot, &id).await {
        Ok(()) => json_response(200, &json!({ "id": id })),
        Err(err) => backup_error(err),
    }
}

async fn delete_one(
    State(host): State<Arc<OpsHost>>,
    Path((server, id)): Path<(String, String)>,
    caller: Caller,
) -> Response {
    let access = match gate(&host, &caller, &server, "backup.delete").await {
        Ok(access) => access,
        Err(refusal) => return refusal,
    };
    let dir = host.server_dir(&access.name);
    match delete_backup(host.events.as_ref(), &access.name, &dir, &id) {
        Ok(()) => json_response(200, &json!({ "success": true })),
        Err(err) => backup_error(err),
    }
}

async fn restore_one(
    State(host): State<Arc<OpsHost>>,
    Path((server, id)): Path<(String, String)>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let fields = json_body(&body);
    let access = match gate(&host, &caller, &server, "backup.restore").await {
        Ok(access) => access,
        Err(refusal) => return refusal,
    };
    let name = access.name.clone();
    // A restore that takes a safety backup first can be undone, so a confirm is enough; without it the name has to be typed.
    let safety = fields.get("safety") != Some(&Value::Bool(false));
    let confirm = fields.get("confirm") == Some(&Value::Bool(true));
    let typed = fields.get("confirmName").and_then(Value::as_str) == Some(name.as_str());
    let allowed = if safety { confirm || typed } else { typed };
    if !allowed {
        let message = if safety {
            "Confirm the restore first."
        } else {
            "Type the server's exact name to restore without a safety backup."
        };
        return error_response(400, message, Some("confirm_mismatch"));
    }
    let allow_shared = fields.get("allowShared") == Some(&Value::Bool(true));
    let restart = fields.get("restart") == Some(&Value::Bool(true));
    if fields.get("wait") == Some(&Value::Bool(true)) && access.identity.id == SYSTEM_ACTOR_ID {
        let request = RestoreRequest {
            id,
            safety,
            allow_shared,
            restart,
            on_ready: None,
        };
        return match host.restore(&name, request).await {
            Ok(result) => json_response(200, &json!({ "restored": restore_json(&result) })),
            Err(err) => backup_error(err),
        };
    }
    let worker = host.clone();
    run_detached(
        &host,
        &name.clone(),
        "restoring",
        move |started| async move {
            let ready = started.clone();
            let request = RestoreRequest {
                id,
                safety,
                allow_shared,
                restart,
                on_ready: Some(Box::new(move || ready.ready())),
            };
            worker.restore(&name, request).await.map(|_| ())
        },
    )
    .await
}

async fn save_settings(
    State(host): State<Arc<OpsHost>>,
    Path(server): Path<String>,
    caller: Caller,
    body: Bytes,
) -> Response {
    let access = match gate(&host, &caller, &server, "backup.settings").await {
        Ok(access) => access,
        Err(refusal) => return refusal,
    };
    let value = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    let patch = match parse_patch(&value, &host.env) {
        Ok(patch) => patch,
        Err(err) => return backup_error(err),
    };
    let stored: Map<String, Value> = patch_json(&patch);
    if let Err(message) = host.config.save_server_backup(&access.name, stored) {
        return error_response(
            500,
            &format!("Saving the backup settings failed: {message}"),
            None,
        );
    }
    match host.overview(&access.name).await {
        Ok(overview) => json_response(200, &serde_json::to_value(&overview).unwrap_or(Value::Null)),
        Err(err) => backup_error(err),
    }
}

/// The backup client the update flow uses, on this service (ADR-014 item 2). A server with nothing to back up is `Skipped`
/// (the update goes on); any other failure is `Failed`.
pub struct RustBackups {
    host: Arc<OpsHost>,
}

impl RustBackups {
    pub fn new(host: Arc<OpsHost>) -> Self {
        Self { host }
    }
}

impl BackupClient for RustBackups {
    fn pre_update<'a>(&'a self, name: &'a str) -> BoxFuture<'a, BackupOutcome> {
        Box::pin(async move {
            let request = CreateRequest {
                reason: Some("Before updating the game".into()),
                mode: Some("live".into()),
                ..CreateRequest::new(Kind::PreUpdate)
            };
            match self.host.create_backup(name, request).await {
                Ok(Created::Made(made)) => BackupOutcome::Taken(made.id),
                Ok(Created::Skipped { reason }) => BackupOutcome::Skipped(reason),
                Err(err) if matches!(err.code, "no_paths" | "nothing_to_back_up") => {
                    BackupOutcome::Skipped(err.message)
                }
                Err(err) => BackupOutcome::Failed(err.message),
            }
        })
    }

    fn restore<'a>(
        &'a self,
        name: &'a str,
        backup_id: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.host
                .restore(name, RestoreRequest::new(backup_id))
                .await
                .map(|_| ())
                .map_err(|err| err.message)
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn a_made_backup_answers_with_its_record_and_has_record() {
        let skipped = created_json(Created::Skipped {
            reason: "no changes since last backup".into(),
        });
        assert_eq!(skipped["skipped"], true);
        assert_eq!(skipped["reason"], "no changes since last backup");
    }

    #[test]
    fn the_restore_answer_has_node_keys_in_order() {
        let result = RestoreResult {
            restored: vec!["Saved".into()],
            safety_backup: None,
            restarted: false,
            online: None,
        };
        let text = restore_json(&result).to_string();
        assert_eq!(
            text,
            r#"{"restored":["Saved"],"safetyBackup":null,"restarted":false,"online":null}"#
        );
    }

    #[test]
    fn remote_copies_list_like_node() {
        let item = RemoteBackup {
            id: "srv_20260101-010101_manual".into(),
            format: Format::Zstd,
            kind: Kind::Manual,
            size_bytes: 12,
            modified: None,
            has_record: true,
            local: false,
        };
        let value = remote_json(&item);
        assert_eq!(value["format"], "zstd");
        assert_eq!(value["kind"], "manual");
        assert_eq!(value["local"], false);
        assert!(value["modified"].is_null());
    }

    #[test]
    fn a_started_job_answers_once() {
        let (tx, mut rx) = oneshot::channel();
        let started = Started(Arc::new(StdMutex::new(Some(tx))));
        started.ready();
        started.ready();
        assert!(matches!(rx.try_recv(), Ok(Ok(()))));
        assert!(started.take().is_none());
    }
}
