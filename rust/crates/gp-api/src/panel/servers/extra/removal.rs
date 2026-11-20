//! Removing a server (Node's `services/serverRemoval.js`, and the `removal` and `DELETE` routes of `routes/api.js`).
//! Taking a server out of the panel is reversible; deleting its files is not, so files are only deleted where the panel is
//! sure it made them, and refused everywhere else with the reason.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use gp_process::entry::ServerEntry;
use gp_process::poll::probe;
use gp_process::state as proc_state;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::super::cfg::managed::{inside, normalise, resolve};
use super::access::{admin_and_server, name_of};
use crate::panel::PanelHost;
use crate::routes::{error_response, json_body, json_response, Caller};

/// The file a folder carries when the panel made it: it names the server, so a folder that is another server's is kept.
pub const MARKER_FILE: &str = ".godlypanel-server.json";

const IMPORTED: &str = "This server was imported, so GodlyPanel won't delete files it didn't create. Remove it from the panel, then delete its folder yourself if you want it gone.";
const SHARED: &str = "Its install is shared with other servers, so only this server's own start script is removed; the game install stays.";

/// The places the process and the user's profile point at (Node's `systemPlaces` and `protectedPlaces` inputs).
pub struct Env {
    /// The Windows system folders that are set (never deleted, nor anything that holds them).
    pub system: Vec<String>,
    /// The user's profile folder, or "" when it is not known.
    pub home: String,
    /// The temp folder.
    pub temp: PathBuf,
    /// The panel's data folder.
    pub data_dir: PathBuf,
}

impl Env {
    /// The environment of this process.
    pub fn from_process(data_dir: &Path) -> Env {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let system = [
            "SystemRoot",
            "windir",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramData",
        ]
        .iter()
        .filter_map(|name| var(name))
        .collect();
        let home = var("USERPROFILE")
            .or_else(|| var("HOME"))
            .unwrap_or_default();
        Env {
            system,
            home,
            temp: std::env::temp_dir(),
            data_dir: data_dir.to_path_buf(),
        }
    }

    /// The folders that are never deleted, normalised (Node's `protectedPlaces`).
    fn protected(&self) -> Vec<String> {
        let mut places: Vec<String> = Vec::new();
        if !self.home.is_empty() {
            places.push(self.home.clone());
            let home = Path::new(&self.home);
            for folder in [
                "Desktop",
                "Documents",
                "Downloads",
                "AppData",
                "Pictures",
                "Videos",
                "Music",
            ] {
                places.push(home.join(folder).to_string_lossy().into_owned());
            }
        }
        places.push(self.temp.to_string_lossy().into_owned());
        places.push(self.data_dir.to_string_lossy().into_owned());
        if let Some(parent) = self.data_dir.parent() {
            places.push(parent.to_string_lossy().into_owned());
        }
        places
            .iter()
            .filter(|p| !p.is_empty())
            .map(|p| normalise(p))
            .collect()
    }
}

/// What deleting a server's files would do (Node's `planRemoval`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub can_delete_files: bool,
    pub mode: &'static str,
    pub target: Option<String>,
    pub script: Option<String>,
    pub reason: Option<String>,
}

impl Plan {
    fn refuse(reason: &str) -> Plan {
        Plan {
            can_delete_files: false,
            mode: "none",
            target: None,
            script: None,
            reason: Some(reason.to_string()),
        }
    }

    /// The plan's fields in Node's order.
    pub fn json(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("canDeleteFiles".into(), json!(self.can_delete_files));
        out.insert("mode".into(), json!(self.mode));
        out.insert("target".into(), json!(self.target));
        out.insert("script".into(), json!(self.script));
        out.insert("reason".into(), json!(self.reason));
        out
    }
}

/// A non-empty string field of the record (Node's truthy check for a path).
fn non_empty(server: &Value, key: &str) -> Option<String> {
    server
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Whether a normalised folder is the top of a drive (or of a filesystem root), which is never deleted.
fn is_top(dir: &str) -> bool {
    let path = Path::new(dir);
    match path.parent() {
        None => true,
        Some(parent) => parent.as_os_str().is_empty() || parent == path,
    }
}

/// The plan for a server, given the other servers and the environment (Node's `planRemoval`, which decides without touching disk).
pub fn plan_removal(server: &Value, servers: &[Value], env: &Env) -> Plan {
    if server.get("source").and_then(Value::as_str) != Some("created") {
        return Plan::refuse(IMPORTED);
    }
    let Some(install) = non_empty(server, "installDir") else {
        return Plan::refuse("This server has no install folder recorded.");
    };
    let dir = normalise(&install);
    if is_top(&dir) {
        return Plan::refuse("Its install folder is the top of a drive, which is never deleted.");
    }
    if env.system.iter().any(|place| {
        let place = normalise(place);
        inside(&dir, &place) || inside(&place, &dir)
    }) {
        return Plan::refuse(
            "Its install folder is in a Windows system location, so nothing is deleted.",
        );
    }
    for place in env.protected() {
        // The place itself, something inside it the panel does not own, or a parent that would take a protected place along.
        if dir == place || inside(&place, &dir) {
            return Plan::refuse(&format!(
                "Its install folder ({install}) is, or contains, a protected location, so nothing is deleted."
            ));
        }
    }

    // A script outside the install folder means the entry does not look like one the panel laid out.
    let script = non_empty(server, "startScriptPath").map(|s| resolve(&s));
    if let Some(script) = &script {
        if !inside(&normalise(&script.to_string_lossy()), &dir) {
            return Plan::refuse("Its start script isn't inside its install folder, so it doesn't look like a folder the panel laid out.");
        }
    }
    let script_text = script.as_ref().map(|s| s.to_string_lossy().into_owned());

    let name = server.get("name");
    let shared = servers
        .iter()
        .filter(|s| s.get("name") != name)
        .filter_map(|s| non_empty(s, "installDir"))
        .any(|other| {
            let other = normalise(&other);
            inside(&other, &dir) || inside(&dir, &other)
        });
    if shared {
        if script_text.is_none() {
            return Plan::refuse("Its install is shared with other servers and it has no start script of its own to remove.");
        }
        return Plan {
            can_delete_files: true,
            mode: "script",
            target: None,
            script: script_text,
            reason: Some(SHARED.to_string()),
        };
    }
    Plan {
        can_delete_files: true,
        mode: "folder",
        target: Some(resolve(&install).to_string_lossy().into_owned()),
        script: script_text,
        reason: None,
    }
}

/// Node's `isServerRunning`: the poller's reading, confirmed by a fresh probe, or the program still alive.
pub async fn is_running(host: &PanelHost, server: &Value) -> bool {
    let Ok(entry) = serde_json::from_value::<ServerEntry>(server.clone()) else {
        return false;
    };
    let engine = &host.process.engine;
    let polled = host
        .process
        .poller
        .status(&entry.name)
        .is_some_and(|s| s.online);
    let seen_online = polled
        && probe(engine, &entry, proc_state::shared_snapshot())
            .await
            .online;
    proc_state::is_server_running(engine, &entry, seen_online).await
        || (polled && proc_state::is_program_alive(engine, &entry, false).await == Some(true))
}

/// Node's `isFullyStopped`. A record the engine cannot read counts as not stopped.
pub async fn fully_stopped(host: &PanelHost, server: &Value) -> bool {
    match serde_json::from_value::<ServerEntry>(server.clone()) {
        Ok(entry) => proc_state::is_fully_stopped(&host.process.engine, &entry).await,
        Err(_) => false,
    }
}

/// `GET /api/server/:serverName/removal`: what deleting would do, and whether the server is running.
pub async fn show(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let servers = host.content.servers.all().await;
    let env = Env::from_process(&host.state.dirs.data_dir);
    let mut out = plan_removal(&server, &servers, &env).json();
    out.insert("running".into(), json!(is_running(&host, &server).await));
    json_response(200, &Value::Object(out))
}

/// A failed removal: the message, and the code the panel answers with (Node's `err.code`).
#[derive(Debug)]
pub struct RemoveError {
    pub code: Option<&'static str>,
    pub message: String,
}

impl RemoveError {
    fn plain(message: impl Into<String>) -> RemoveError {
        RemoveError {
            code: None,
            message: message.into(),
        }
    }
}

/// What a removal did (Node's `removeServerCompletely` result).
#[derive(Debug, Default)]
pub struct Removed {
    pub removed_from_panel: bool,
    pub files_deleted: bool,
    pub deleted: Option<String>,
    pub note: Option<String>,
}

/// Node's `removeServerCompletely`. Files go first: if they cannot all be deleted the server stays in the panel.
pub async fn remove_completely(
    host: &PanelHost,
    server: &Value,
    delete_files: bool,
) -> Result<Removed, RemoveError> {
    let servers = host.content.servers.all().await;
    let env = Env::from_process(&host.state.dirs.data_dir);
    let plan = plan_removal(server, &servers, &env);
    let name = name_of(server);
    let mut result = Removed::default();

    if delete_files {
        if !plan.can_delete_files {
            return Err(RemoveError {
                code: Some("files_protected"),
                message: plan.reason.unwrap_or_default(),
            });
        }
        if plan.mode == "folder" {
            let target = plan.target.clone().unwrap_or_default();
            let marker_name =
                read_marker(Path::new(&target)).and_then(|marker| non_empty(&marker, "name"));
            if let Some(owner) = marker_name.filter(|owner| *owner != name) {
                return Err(RemoveError {
                    code: Some("files_protected"),
                    message: format!("That folder belongs to a server named \"{owner}\", so nothing was deleted."),
                });
            }
            remove_tree(PathBuf::from(&target)).await;
            if Path::new(&target).exists() {
                return Err(RemoveError {
                    code: Some("files_in_use"),
                    message: "Some files couldn't be deleted, usually because a program still has them open. The server was left in the panel; close whatever is using them and try again.".to_string(),
                });
            }
            result.deleted = Some(target);
        } else if let (true, Some(script)) = (plan.mode == "script", plan.script.clone()) {
            remove_file_if_present(Path::new(&script))?;
            remove_file_if_present(Path::new(&format!("{script}.bak")))?;
            result.deleted = Some(script);
        }
        result.files_deleted = true;
        result.note = plan.reason.clone();
    }

    host.content
        .servers
        .remove(&name)
        .await
        .map_err(|err| RemoveError::plain(err.to_string()))?;
    forget_state(host, &name);
    host.process
        .hub
        .broadcast_all(&json!({ "type": "server_removed", "serverName": name }));
    result.removed_from_panel = true;
    Ok(result)
}

/// The marker a folder carries, if it has one that parses.
fn read_marker(dir: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(dir.join(MARKER_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Deletes a folder tree, retrying as Node's `fs.rm` does while a program lets go of it. A folder still there afterwards is
/// the caller's to report.
async fn remove_tree(dir: PathBuf) {
    let _ = tokio::task::spawn_blocking(move || {
        for attempt in 0..=6 {
            match std::fs::remove_dir_all(&dir) {
                Ok(()) => return,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) if attempt < 6 => std::thread::sleep(Duration::from_millis(400)),
                Err(_) => return,
            }
        }
    })
    .await;
}

fn remove_file_if_present(path: &Path) -> Result<(), RemoveError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(RemoveError::plain(err.to_string())),
    }
}

/// Node's `removeStateFor`: what the engine and the panel's own files keep about the server. Each one is best effort.
fn forget_state(host: &PanelHost, name: &str) {
    let engine = &host.process.engine;
    engine.pids.forget(name);
    engine.intent.forget(name);
    host.process.supervisor.reset_recovery(name);

    let state = host.state.dirs.data_dir.join("state");
    forget_key(&state.join("auto-update-settings.json"), name, None);
    forget_key(&state.join("server-options.json"), name, None);
    let key = Sha256::digest(name.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    forget_key(&state.join("pack-shares.json"), &key[..24], Some("shares"));

    let log = gp_process::logs::server_log_path(&engine.logs_dir, name);
    let rotated = PathBuf::from(format!("{}.1", log.to_string_lossy()));
    let _ = std::fs::remove_file(&log);
    let _ = std::fs::remove_file(&rotated);
}

/// Drops one key from a JSON object file (under `inner` when the object sits there), and writes it back only when the key was there.
fn forget_key(path: &Path, key: &str, inner: Option<&str>) {
    let Ok(Some(mut root)) = gp_store::atomic::read_json(path) else {
        return;
    };
    let target = match inner {
        Some(field) => root.get_mut(field),
        None => Some(&mut root),
    };
    let Some(Value::Object(map)) = target else {
        return;
    };
    if map.remove(key).is_none() {
        return;
    }
    if let Err(err) = gp_store::atomic::write_json_atomic(path, &root) {
        tracing::warn!("Could not update {}: {err}", path.display());
    }
}

/// `DELETE /api/server/:serverName`: Node's order: the name confirmation, the running check, then the removal.
pub async fn delete(
    State(host): State<Arc<PanelHost>>,
    caller: Caller,
    UrlPath(name): UrlPath<String>,
    body: Bytes,
) -> Response {
    let server = match admin_and_server(&host, &caller, &name).await {
        Ok(server) => server,
        Err(refused) => return refused,
    };
    let body = json_body(&body);
    let delete_files = body.get("deleteFiles") == Some(&Value::Bool(true));
    let server_name = name_of(&server);
    if body.get("confirmName") != Some(&Value::String(server_name.clone())) {
        return error_response(
            400,
            "Type the server's exact name to confirm.",
            Some("confirm_mismatch"),
        );
    }
    if is_running(&host, &server).await {
        return error_response(
            409,
            "Stop the server first. A running server can't be removed.",
            Some("server_running"),
        );
    }
    match remove_completely(&host, &server, delete_files).await {
        Ok(removed) => {
            // The schedules and metrics of the server go with it (Node's `ops.forgetServer`).
            host.ops.forget_server(&server_name);
            json_response(
                200,
                &json!({
                    "success": true,
                    "removedFromPanel": removed.removed_from_panel,
                    "filesDeleted": removed.files_deleted,
                    "deleted": removed.deleted,
                    "note": removed.note,
                }),
            )
        }
        Err(err) => {
            let status = if err.code == Some("files_protected") {
                400
            } else {
                500
            };
            if status == 500 {
                tracing::error!("Removing {server_name} failed: {}", err.message);
            }
            error_response(status, &err.message, err.code)
        }
    }
}
