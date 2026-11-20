//! Panel area: cloning a server (Node's `services/cloneService.js`, `POST /api/server/:serverName/clone` and
//! `GET /api/clone-jobs/:id`). A copy is a second server the panel made: its own name, folder, ports and RCON password, with the
//! whole install folder (world included) copied. Only a server the panel created in a folder of its own can be cloned, since an
//! imported one does not say which files make up its game.
//!
//! The copy runs in the background. Its progress goes to the administrators' live stream (`clone_progress`) and to
//! `clone-jobs/:id`. A failed copy leaves nothing half-made behind.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{SecondsFormat, Utc};
use gp_install::creation::{check_copy, slugify, ServerSpec};
use gp_ops::storage::format_bytes;
use gp_process::activity::{Activity, ActivityEvent, Level};
use regex::{NoExpand, Regex};
use serde_json::{json, Map, Value};

use crate::audit::one_line;
use crate::content_routes::creation::{creation_config, suggest};
use crate::hub::Audience;
use crate::ops_routes::adapters::activity_listener;
use crate::panel::look::templates::{Catalog, Template};
use crate::panel::players::ports::apply_to_copy;
use crate::panel::players::PlayersHost;
use crate::panel::servers::extra::removal::{fully_stopped, plan_removal, Env, MARKER_FILE};
use crate::panel::PanelHost;
use crate::routes::{
    error_response, finish_admin, json_body, json_response, require_admin, Caller,
};

/// The range a port must be in (Node's `validateNewServer`: whole numbers from 1024 to 65535).
const PORT_MIN: i64 = 1024;
const PORT_MAX: i64 = 65535;
/// The largest text file whose references to the old server are rewritten (Node's `withNeighbours`).
const TEXT_FILE_LIMIT: u64 = 1024 * 1024;
/// The text files of a server's folder that may carry its old name, password or path.
const TEXT_EXTENSIONS: [&str; 10] = [
    "ini",
    "json",
    "xml",
    "properties",
    "cfg",
    "conf",
    "txt",
    "bat",
    "cmd",
    "yaml",
];

/// One clone, as Node's job object shows it.
#[derive(Clone)]
struct Job {
    id: String,
    status: &'static str,
    name: String,
    from: String,
    bytes: u64,
    ports: Map<String, Value>,
    error: Option<String>,
    finished_at: Option<String>,
    warnings: Option<Vec<String>>,
}

impl Job {
    /// The job as the routes send it, in Node's key order.
    fn json(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), json!(self.id));
        out.insert("status".into(), json!(self.status));
        out.insert("name".into(), json!(self.name));
        out.insert("from".into(), json!(self.from));
        out.insert("bytes".into(), json!(self.bytes));
        out.insert("ports".into(), Value::Object(self.ports.clone()));
        out.insert("error".into(), json!(self.error));
        out.insert("finishedAt".into(), json!(self.finished_at));
        if let Some(warnings) = &self.warnings {
            out.insert("warnings".into(), json!(warnings));
        }
        Value::Object(out)
    }
}

/// The state of the clone routes: the panel, the port checks of the players area, the activity log and the jobs.
pub struct CloneHost {
    panel: Arc<PanelHost>,
    players: PlayersHost,
    activity: Activity,
    jobs: Mutex<HashMap<String, Job>>,
}

/// The clone routes, merged into the jobs area.
pub fn routes(panel: Arc<PanelHost>) -> Router {
    let log = panel
        .state
        .dirs
        .data_dir
        .join("state")
        .join("activity.jsonl");
    let activity = Activity::new(log, Some(activity_listener(panel.process.clone())));
    let host = Arc::new(CloneHost {
        players: PlayersHost::new(panel.clone()),
        panel,
        activity,
        jobs: Mutex::new(HashMap::new()),
    });
    Router::new()
        .route("/api/server/{serverName}/clone", post(start))
        .route("/api/clone-jobs/{id}", get(job))
        .with_state(host)
}

/// Why a clone is refused: a named refusal (Node's `CloneError`, with its status) or a plain error, which Node answers as 500.
enum Refusal {
    Named {
        message: String,
        code: &'static str,
        status: u16,
    },
    Plain(String),
}

fn named(message: impl Into<String>, code: &'static str, status: u16) -> Refusal {
    Refusal::Named {
        message: message.into(),
        code,
        status,
    }
}

/// What a clone has settled before any copying starts.
struct Plan {
    name: String,
    ports: Map<String, Value>,
    dest: PathBuf,
    bytes: u64,
}

/// `POST /api/server/:serverName/clone`: starts the copy and answers 202 with its job.
async fn start(
    State(host): State<Arc<CloneHost>>,
    UrlPath(server): UrlPath<String>,
    caller: Caller,
    body: Bytes,
) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let Some(source) = host.panel.content.servers.get(&server).await else {
        return error_response(404, "Server not found", None);
    };
    let fields = json_body(&body);
    let requested = match fields.get("name") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    };
    let session = match fields.get("sessionName") {
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.trim().to_string()),
        _ => None,
    };
    let wanted = match fields.get("ports") {
        Some(Value::Object(ports)) => Some(ports.clone()),
        _ => None,
    };
    let res = match plan_and_start(&host, &source, &requested, session, wanted.as_ref()).await {
        Ok(job) => json_response(202, &job),
        Err(Refusal::Named {
            message,
            code,
            status,
        }) => error_response(status, &message, Some(code)),
        Err(Refusal::Plain(message)) => error_response(500, &message, None),
    };
    finish_admin(
        &host.panel.state,
        &caller,
        "POST",
        "/server/:serverName/clone",
        &format!("cloned {}", one_line(&server, 80)),
        res,
    )
}

/// `GET /api/clone-jobs/:id`: the job, or 404.
async fn job(State(host): State<Arc<CloneHost>>, UrlPath(id): UrlPath<String>) -> Response {
    let found = lock(&host.jobs).get(&id).map(Job::json);
    match found {
        Some(job) => json_response(200, &job),
        None => error_response(404, "No such job.", None),
    }
}

/// Checks the clone (Node's `planClone`), then records the job and starts the copy in the background.
async fn plan_and_start(
    host: &Arc<CloneHost>,
    source: &Value,
    requested: &str,
    session: Option<String>,
    wanted: Option<&Map<String, Value>>,
) -> Result<Value, Refusal> {
    let plan = plan(host, source, requested, wanted).await?;
    let job = Job {
        id: new_id(),
        status: "copying",
        name: plan.name.clone(),
        from: text_of(source, "name"),
        bytes: plan.bytes,
        ports: plan.ports.clone(),
        error: None,
        finished_at: None,
        warnings: None,
    };
    let id = job.id.clone();
    let snapshot = job.json();
    lock(&host.jobs).insert(id.clone(), job.clone());
    broadcast(host, &job);
    let task_host = host.clone();
    let task_source = source.clone();
    tokio::spawn(async move {
        run(task_host, id, task_source, plan, session).await;
    });
    Ok(snapshot)
}

/// Node's `planClone`: everything that can be checked before any copying starts.
async fn plan(
    host: &Arc<CloneHost>,
    source: &Value,
    requested: &str,
    wanted: Option<&Map<String, Value>>,
) -> Result<Plan, Refusal> {
    let name = requested.trim().to_string();
    if name.is_empty() {
        return Err(named("Give the new server a name.", "no_name", 400));
    }
    let servers = host.panel.content.servers.all().await;
    let lower = name.to_lowercase();
    if servers
        .iter()
        .any(|s| text_of(s, "name").to_lowercase() == lower)
    {
        return Err(named(
            format!("A server named \"{name}\" already exists."),
            "name_taken",
            400,
        ));
    }

    let catalog = Catalog::load(&suggest::games_dir());
    let template = catalog
        .of_server(source)
        .cloned()
        .ok_or_else(unknown_game)?;
    if template.shared {
        return Err(named("This game's servers share one install. To add another, create a new server from the template instead.", "shared_install", 400));
    }
    let env = Env::from_process(&host.panel.state.dirs.data_dir);
    let removal = plan_removal(source, &servers, &env);
    if !removal.can_delete_files || removal.mode != "folder" {
        return Err(named(
            format!(
                "Only a server the panel created, in a folder of its own, can be cloned. {}",
                removal.reason.unwrap_or_default()
            ),
            "not_clonable",
            400,
        ));
    }
    if !fully_stopped(&host.panel, source).await {
        return Err(named(
            "Stop the server first, so its files are copied in one piece.",
            "server_running",
            409,
        ));
    }

    // The checks read the game's name, ports and companion ports, which the template has for a pack and a built-in game alike.
    let spec =
        ServerSpec::from_pack(&check_pack(&template)).map_err(|err| Refusal::Plain(err.0))?;

    // The copy's ports: the ones asked for when they are whole numbers, else the next free ones (Node's `suggestParams`).
    let suggested = suggest::suggest(&host.panel.content, &template)
        .await
        .map_err(Refusal::Plain)?;
    let mut ports = Map::new();
    for key in &template.port_keys {
        let asked = wanted.and_then(|w| w.get(key)).and_then(Value::as_i64);
        let value = match asked {
            Some(port) => Value::from(port),
            None => suggested.ports.get(key).cloned().unwrap_or(Value::Null),
        };
        ports.insert(key.clone(), value);
    }
    let mut numbers: BTreeMap<String, u16> = BTreeMap::new();
    for key in &template.port_keys {
        let port = ports.get(key).and_then(Value::as_i64).unwrap_or(0);
        if !(PORT_MIN..=PORT_MAX).contains(&port) {
            return Err(Refusal::Plain(format!(
                "{} must be a whole number from 1024 to 65535.",
                label_of(&spec, key)
            )));
        }
        numbers.insert(key.clone(), u16::try_from(port).unwrap_or(0));
    }
    let config = creation_config(&host.panel.content.dirs);
    check_copy(
        &spec,
        &name,
        &numbers,
        config.panel_port,
        &config.reserved_ports,
        &servers,
    )
    .map_err(|err| Refusal::Plain(err.message.clone()))?;

    let dest = config.servers_root.join(slugify(&name));
    if dest.exists() {
        return Err(named(
            format!("The folder {} already exists.", dest.display()),
            "folder_exists",
            400,
        ));
    }

    let source_dir = text_of(source, "installDir");
    let bytes = {
        let dir = PathBuf::from(&source_dir);
        tokio::task::spawn_blocking(move || dir_size(&dir))
            .await
            .map_err(|err| Refusal::Plain(err.to_string()))?
    };
    if let Some(free) = free_bytes_for(&dest) {
        if bytes > 0 && (free as f64) < (bytes as f64) * 1.2 {
            return Err(named(
                format!(
                    "Not enough free disk space: about {} needed, {} free.",
                    format_bytes(bytes),
                    format_bytes(free)
                ),
                "disk_full",
                507,
            ));
        }
    }
    Ok(Plan {
        name,
        ports,
        dest,
        bytes,
    })
}

/// The fields of a pack that the copy's checks read, taken from the template: its game, its ports (with their labels) and its
/// companion ports. Works for a pack and for a built-in game, whose listing carries the same.
fn check_pack(template: &Template) -> Value {
    let ports = template
        .listing
        .as_ref()
        .and_then(|listing| listing.get("ports"))
        .filter(|ports| ports.is_array())
        .cloned()
        .unwrap_or_else(|| {
            Value::Array(
                template
                    .port_keys
                    .iter()
                    .map(|key| json!({ "key": key, "label": key }))
                    .collect(),
            )
        });
    json!({
        "game": { "id": template.id, "name": template.name },
        "port": ports,
        "implicit_port": template.implicit,
    })
}

fn unknown_game() -> Refusal {
    named(
        "The panel doesn't know this game, so it can't clone it.",
        "unknown_game",
        400,
    )
}

/// The label a port has in the game's pack (what messages call it).
fn label_of(spec: &ServerSpec, key: &str) -> String {
    spec.ports
        .iter()
        .find(|p| p.key == key)
        .map_or_else(|| key.to_string(), |p| p.label.clone())
}

/// Runs the copy and reports how it ended: done with the warnings, or failed with nothing left behind.
async fn run(host: Arc<CloneHost>, id: String, source: Value, plan: Plan, session: Option<String>) {
    let mut registered = false;
    let outcome = copy_and_register(
        &host,
        &id,
        &source,
        &plan,
        session.as_deref(),
        &mut registered,
    )
    .await;
    let from = text_of(&source, "name");
    match outcome {
        Ok(warnings) => {
            update(&host, &id, |job| {
                job.status = "done";
                job.finished_at = Some(now_iso());
                job.warnings = Some(warnings);
            });
            log(
                &host,
                "server.cloned",
                &plan.name,
                Level::Info,
                format!("Cloned {from} as {}.", plan.name),
                Some(json!({ "from": from })),
            );
        }
        Err(message) => {
            if registered {
                let _ = host.panel.content.servers.remove(&plan.name).await;
            }
            let dest = plan.dest.clone();
            let _ = tokio::task::spawn_blocking(move || fs::remove_dir_all(dest)).await;
            update(&host, &id, |job| {
                job.status = "failed";
                job.error = Some(message.clone());
                job.finished_at = Some(now_iso());
            });
            log(
                &host,
                "server.clone_failed",
                &from,
                Level::Error,
                format!("Cloning {from} as {} failed: {message}", plan.name),
                None,
            );
        }
    }
}

/// The copy itself (Node's `run`): the folder, the entry under the new name, the text files, the registration and the ports.
/// `registered` says the entry was added, so a failure takes it back out.
async fn copy_and_register(
    host: &Arc<CloneHost>,
    id: &str,
    source: &Value,
    plan: &Plan,
    session: Option<&str>,
    registered: &mut bool,
) -> Result<Vec<String>, String> {
    let source_dir = text_of(source, "installDir")
        .trim_end_matches(['/', '\\'])
        .to_string();
    let from = PathBuf::from(&source_dir);
    let dest = plan.dest.clone();
    {
        let (from, to) = (from.clone(), dest.clone());
        tokio::task::spawn_blocking(move || copy_tree(&from, &to))
            .await
            .map_err(|err| err.to_string())?
            .map_err(|err| format!("Copying the files failed ({err})."))?;
    }
    update(host, id, |job| job.status = "configuring");

    // The copy gets its own RCON password, and every reference to the old name, folder, password and session name is rewritten.
    let old_rcon = non_empty(source, "rconPassword");
    let new_rcon = old_rcon.as_ref().map(|_| random_password());
    let mut pairs = vec![Pair::loose(&source_dir, &dest.to_string_lossy())];
    if let (Some(old), Some(new)) = (&old_rcon, &new_rcon) {
        pairs.push(Pair::exact(old, new));
    }
    pairs.push(Pair::loose(
        &format!("\"{}\"", text_of(source, "name")),
        &format!("\"{}\"", plan.name),
    ));
    if let (Some(session), Some(old)) = (session, non_empty(source, "sessionName")) {
        if session != old {
            pairs.push(Pair::loose(&old, session));
        }
    }

    let mut rest = source.as_object().cloned().unwrap_or_default();
    rest.remove("id");
    rest.remove("createdAt");
    let mut entry = match rewrite_value(&Value::Object(rest), &pairs) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    entry.insert("name".into(), json!(plan.name));
    entry.insert("source".into(), json!("created"));
    entry.insert("autoUpdate".into(), json!(false));
    if let Some(session) = session {
        entry.insert("sessionName".into(), json!(session));
    }

    let marker = json!({
        "name": plan.name,
        "createdAt": now_iso(),
        "note": "Created by GodlyPanel. Safe to leave; the panel checks it before deleting this folder.",
    });
    let marker_text = serde_json::to_string_pretty(&marker).map_err(|err| err.to_string())?;
    let files = named_files(&entry);
    let pairs_for_files = pairs;
    let dest_for_marker = dest.clone();
    tokio::task::spawn_blocking(move || {
        fs::write(dest_for_marker.join(MARKER_FILE), marker_text)?;
        for file in with_neighbours(&files) {
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            let next = rewrite_text(&text, &pairs_for_files);
            if next != text {
                let _ = fs::write(&file, next);
            }
        }
        Ok::<(), std::io::Error>(())
    })
    .await
    .map_err(|err| err.to_string())?
    .map_err(|err| err.to_string())?;

    host.panel
        .content
        .servers
        .add(Value::Object(entry))
        .await
        .map_err(|err| err.to_string())?;
    *registered = true;

    let current = host
        .panel
        .content
        .servers
        .get(&plan.name)
        .await
        .ok_or_else(|| "The copy could not be read back.".to_string())?;
    apply_to_copy(&host.players, &current, &plan.ports).await
}

/// The files a server's entry names: its start script and settings files.
fn named_files(entry: &Map<String, Value>) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    if let Some(script) = entry.get("startScriptPath").and_then(Value::as_str) {
        files.push(script.to_string());
    }
    if let Some(paths) = entry.get("configPaths").and_then(Value::as_object) {
        files.extend(paths.values().filter_map(Value::as_str).map(str::to_string));
    }
    if let Some(config) = entry.get("configPath").and_then(Value::as_str) {
        files.push(config.to_string());
    }
    files.retain(|f| !f.is_empty());
    files
}

/// The given files and the small text files beside them (not in subfolders).
fn with_neighbours(files: &[String]) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for file in files {
        if let Some(dir) = Path::new(file).parent() {
            if !dirs.iter().any(|d| d == dir) {
                dirs.push(dir.to_path_buf());
            }
        }
    }
    for dir in dirs {
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if !kind.is_file() || !is_text_name(&entry.file_name().to_string_lossy()) {
                continue;
            }
            let small = entry
                .metadata()
                .map(|m| m.len() < TEXT_FILE_LIMIT)
                .unwrap_or(false);
            if small && !found.contains(&path) {
                found.push(path);
            }
        }
    }
    found
}

fn is_text_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    TEXT_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(&format!(".{ext}")))
        || lower.ends_with(".yml")
}

/// One text replacement: `loose` ignores letter case, `exact` matches whole words only (a password).
struct Pair {
    from: String,
    to: String,
    exact: bool,
}

impl Pair {
    fn loose(from: &str, to: &str) -> Pair {
        Pair {
            from: from.to_string(),
            to: to.to_string(),
            exact: false,
        }
    }

    fn exact(from: &str, to: &str) -> Pair {
        Pair {
            from: from.to_string(),
            to: to.to_string(),
            exact: true,
        }
    }
}

/// Node's `rewriteStrings` for a text: each pair in turn.
fn rewrite_text(text: &str, pairs: &[Pair]) -> String {
    let mut out = text.to_string();
    for pair in pairs {
        if pair.from.is_empty() {
            continue;
        }
        out = if pair.exact {
            replace_whole(&out, &pair.from, &pair.to)
        } else {
            replace_loose(&out, &pair.from, &pair.to)
        };
    }
    out
}

fn replace_loose(text: &str, from: &str, to: &str) -> String {
    match Regex::new(&format!("(?i){}", regex::escape(from))) {
        Ok(re) => re.replace_all(text, NoExpand(to)).into_owned(),
        Err(_) => text.to_string(),
    }
}

/// Replaces `from` only where it is not inside a longer word of letters and digits.
fn replace_whole(text: &str, from: &str, to: &str) -> String {
    let Ok(re) = Regex::new(&regex::escape(from)) else {
        return text.to_string();
    };
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for found in re.find_iter(text) {
        let before = found.start() == 0 || !bytes[found.start() - 1].is_ascii_alphanumeric();
        let after = found.end() >= bytes.len() || !bytes[found.end()].is_ascii_alphanumeric();
        if before && after {
            out.push_str(&text[last..found.start()]);
            out.push_str(to);
            last = found.end();
        }
    }
    out.push_str(&text[last..]);
    out
}

/// Node's `rewriteStrings` for a value: every string in it, keys left as they are.
fn rewrite_value(value: &Value, pairs: &[Pair]) -> Value {
    match value {
        Value::String(text) => Value::String(rewrite_text(text, pairs)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| rewrite_value(v, pairs)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), rewrite_value(v, pairs)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Copies a folder tree, leaving the panel's marker out (Node's robocopy `/E` with `/XF`).
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy() == MARKER_FILE {
            continue;
        }
        let target = to.join(&name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// The bytes of every file under a folder (Node's `dirSize`).
fn dir_size(dir: &Path) -> u64 {
    let Ok(read) = fs::read_dir(dir) else {
        return 0;
    };
    read.flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => dir_size(&entry.path()),
            Ok(kind) if kind.is_file() => entry.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

/// Free bytes on the volume a folder is on, or would be on (Node's `freeBytesFor`).
fn free_bytes_for(dir: &Path) -> Option<u64> {
    let mut at = dir.to_path_buf();
    while !at.exists() {
        if !at.pop() {
            break;
        }
    }
    let disks = sysinfo::Disks::new_with_refreshed_list().ok()?;
    disks
        .iter()
        .filter(|disk| at.starts_with(disk.mount_point()))
        .max_by_key(|disk| disk.mount_point().as_os_str().len())
        .map(|disk| disk.available_space())
}

/// A string field of a record ("" when it is not one).
fn text_of(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// A non-empty string field of a record.
fn non_empty(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Applies a change to a job, then tells the administrators (Node's `progress`).
fn update(host: &CloneHost, id: &str, change: impl FnOnce(&mut Job)) {
    let snapshot = {
        let mut jobs = lock(&host.jobs);
        let Some(job) = jobs.get_mut(id) else {
            return;
        };
        change(job);
        job.clone()
    };
    broadcast(host, &snapshot);
}

/// The `clone_progress` event: the job's fields, for administrators only.
fn broadcast(host: &CloneHost, job: &Job) {
    let mut payload = Map::new();
    payload.insert("type".into(), json!("clone_progress"));
    payload.insert("jobId".into(), json!(job.id));
    if let Value::Object(fields) = job.json() {
        for (key, value) in fields {
            payload.insert(key, value);
        }
    }
    let book = host.panel.state.roles();
    host.panel
        .process
        .hub
        .broadcast(&Value::Object(payload), &Audience::Admin, &book);
}

fn log(
    host: &CloneHost,
    kind: &str,
    server: &str,
    level: Level,
    message: String,
    data: Option<Value>,
) {
    host.activity.log(ActivityEvent {
        kind: kind.to_string(),
        server: Some(server.to_string()),
        level,
        message,
        data,
    });
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A job id: a random version 4 UUID.
fn new_id() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::getrandom(&mut bytes).is_err() {
        let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        bytes.copy_from_slice(&nanos.to_le_bytes()[..8].repeat(2));
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// A per-server RCON password: 12 random bytes in base64url (Node's `randomPassword`).
fn random_password() -> String {
    let mut bytes = [0u8; 12];
    if getrandom::getrandom(&mut bytes).is_err() {
        bytes = [0x5a; 12];
    }
    URL_SAFE_NO_PAD.encode(bytes)
}

/// An ISO 8601 time in UTC with milliseconds (what Node's `toISOString` gives).
fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn loose_pairs_ignore_case_and_exact_pairs_match_whole_words_only() {
        let pairs = vec![
            Pair::loose("C:/Servers/Old", "C:/Servers/New"),
            Pair::exact("hunter2", "NEWPASS"),
        ];
        let text = "dir=c:/servers/old\nAdminPassword=hunter2\nServerAdminhunter2X=hunter2";
        assert_eq!(
            rewrite_text(text, &pairs),
            "dir=C:/Servers/New\nAdminPassword=NEWPASS\nServerAdminhunter2X=NEWPASS"
        );
    }

    #[test]
    fn a_word_inside_a_longer_word_is_left_alone() {
        assert_eq!(
            replace_whole("admin ServerAdmin admin1", "admin", "root"),
            "root ServerAdmin admin1"
        );
    }

    #[test]
    fn values_are_rewritten_in_every_string_and_keys_are_kept() {
        let pairs = vec![Pair::loose("old", "new")];
        let value = json!({ "old": ["old one", { "x": "OLD" }], "n": 3 });
        assert_eq!(
            rewrite_value(&value, &pairs),
            json!({ "old": ["new one", { "x": "new" }], "n": 3 })
        );
    }

    #[test]
    fn text_files_are_recognised_by_their_extension() {
        assert!(is_text_name("Game.INI"));
        assert!(is_text_name("config.yml"));
        assert!(is_text_name("start.bat"));
        assert!(!is_text_name("world.sav"));
    }

    #[test]
    fn a_job_is_shown_in_nodes_order() {
        let job = Job {
            id: "j".into(),
            status: "done",
            name: "n".into(),
            from: "f".into(),
            bytes: 7,
            ports: Map::new(),
            error: None,
            finished_at: Some("t".into()),
            warnings: Some(vec!["w".into()]),
        };
        let value = job.json();
        let keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "id",
                "status",
                "name",
                "from",
                "bytes",
                "ports",
                "error",
                "finishedAt",
                "warnings"
            ]
        );
    }

    #[test]
    fn job_ids_are_uuids() {
        let id = new_id();
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[14], b'4');
    }
}
