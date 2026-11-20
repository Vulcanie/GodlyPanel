//! Panel area: importing a server bundle (ADR-017). `POST /api/import/plan` says what an import would do, `POST /api/import` starts
//! it in the background, and `GET /api/import-jobs/:id` reads the job. Ported from Node's `services/importJobs.js`, the import
//! routes of `routes/api.js`, and `planImport` (the plan builder, which `services/bundleImport.js` had and the crate does not).
//! The file is read and rebuilt by `gp_bundle` (inspect, import); this module chooses the name and ports, and writes what the
//! crate returns into the stores (the server list, the options, the auto-update toggle, the mod lock and the schedules).
//!
//! One import runs at a time across the panel. A staged upload is removed when its import ends; a file given by path never is.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use axum::body::Bytes;
use axum::extract::{Path as AxPath, State};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use gp_bundle::{BundleError, ImportLimits, ImportPlan, ImportProgress, ImportReport, PortPolicy};
use gp_mods::lock::{LockEntry, ModLocks};
use gp_process::activity::Level;
use serde_json::{json, Map, Value};

use super::bundle_common::{
    auto_update_file, bundle_error, catalog, config_paths, forget_options, generic_failure,
    is_job_id, new_job_id, now_iso, panel_version, reserved_ports, template_id, template_name,
    template_of, template_port_default, template_port_keys, templates, write_options, BundleHost,
    JOB_EXPIRY, MAX_REMEMBERED,
};
use crate::content_routes::bundles::upload::{self, STALE_AFTER};
use crate::routes::{error_response, json_body, json_response, require_admin, Caller};

/// What the person sees when an import fails for a reason that is not theirs to see.
const GENERIC_IMPORT_FAILURE: &str = "The import failed. The panel's log has the details.";
/// The port keys every server may hold; a template's own keys are added to them when a port is checked.
const PORT_KEYS: [&str; 3] = ["port", "queryPort", "rconPort"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Importing,
    Ready,
    Failed,
}

impl Status {
    fn text(self) -> &'static str {
        match self {
            Status::Importing => "importing",
            Status::Ready => "ready",
            Status::Failed => "failed",
        }
    }
}

#[derive(Clone)]
struct Job {
    id: String,
    status: Status,
    phase: Option<&'static str>,
    name: Option<String>,
    game: Option<String>,
    server: Option<String>,
    installing: bool,
    warnings: Vec<String>,
    error: Option<String>,
    code: Option<String>,
    created_at: String,
    finished_at: Option<String>,
}

/// The import jobs, in the order they were made (the oldest first).
#[derive(Default)]
pub struct ImportJobs {
    jobs: Mutex<Vec<Job>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the page is allowed to see: no file, no folder, no cleanup step.
fn public(job: &Job) -> Value {
    json!({
        "id": job.id,
        "status": job.status.text(),
        "phase": job.phase,
        "name": job.name,
        "game": job.game,
        "server": job.server,
        "installing": job.installing,
        "warnings": job.warnings,
        "error": job.error,
        "code": job.code,
        "createdAt": job.created_at,
        "finishedAt": job.finished_at,
    })
}

impl ImportJobs {
    fn get(&self, id: &str) -> Option<Value> {
        lock(&self.jobs).iter().find(|j| j.id == id).map(public)
    }

    fn busy(&self) -> bool {
        lock(&self.jobs)
            .iter()
            .any(|j| j.status == Status::Importing)
    }

    /// Adds a job, and drops the oldest finished ones over the limit.
    fn insert(&self, job: Job) {
        let mut jobs = lock(&self.jobs);
        jobs.push(job);
        let mut i = 0;
        while jobs.len() > MAX_REMEMBERED && i < jobs.len() {
            if jobs[i].status == Status::Importing {
                i += 1;
            } else {
                jobs.remove(i);
            }
        }
    }

    fn update(&self, id: &str, change: impl FnOnce(&mut Job)) {
        if let Some(job) = lock(&self.jobs).iter_mut().find(|j| j.id == id) {
            change(job);
        }
    }

    fn forget(&self, id: &str) {
        lock(&self.jobs).retain(|j| j.id != id);
    }
}

/// The routes of the import jobs, merged in front of the 404.
pub fn routes(bundle: Arc<BundleHost>) -> Router {
    Router::new()
        .route("/api/import/plan", post(plan))
        .route("/api/import", post(start))
        .route("/api/import-jobs/{id}", get(show))
        .with_state(bundle)
}

/// Where a bundle comes from: a staged upload (removed when the import ends) or a full path on this PC (never removed).
enum Source {
    Upload { id: String, file: PathBuf },
    Path { path: PathBuf },
}

impl Source {
    fn file(&self) -> &Path {
        match self {
            Source::Upload { file, .. } => file,
            Source::Path { path } => path,
        }
    }

    /// The answer's `source` field.
    fn json(&self) -> Value {
        match self {
            Source::Upload { id, .. } => json!({ "uploadId": id }),
            Source::Path { path } => json!({ "path": path.to_string_lossy() }),
        }
    }
}

/// The bundle a plan or an import reads: exactly one of a staged upload's id or a full path on this PC.
async fn bundle_source(
    bundle: &BundleHost,
    body: &Map<String, Value>,
) -> Result<Source, BundleError> {
    let has_id = body.contains_key("uploadId");
    let has_path = body.contains_key("path");
    if has_id == has_path {
        return Err(BundleError::bad(
            "bad_input",
            "Give either an uploadId or a path, not both or neither.",
        ));
    }
    if has_id {
        let Some(id) = body.get("uploadId").and_then(Value::as_str) else {
            return Err(BundleError::bad("bad_input", "uploadId must be text."));
        };
        let data = bundle.data_dir();
        let Some(file) = upload::staged_file(&data, id).await else {
            return Err(BundleError::new(
                "no_such_upload",
                404,
                "That upload is gone. Upload the bundle again.",
            ));
        };
        return Ok(Source::Upload {
            id: id.to_string(),
            file,
        });
    }
    let text = body.get("path").and_then(Value::as_str).unwrap_or_default();
    let path = PathBuf::from(text);
    if text.is_empty() || !path.is_absolute() {
        return Err(BundleError::bad(
            "bad_file",
            "Give the full path of a .gpserver file.",
        ));
    }
    // A network address would make this PC sign in to whatever machine the address names, so only local paths are read.
    if text.starts_with('\\') || text.starts_with("//") {
        return Err(BundleError::bad(
            "bad_file",
            "Give a path on this PC, not a network address.",
        ));
    }
    Ok(Source::Path { path })
}

/// `POST /api/import/plan`: what the import would do, read from the manifest only.
async fn plan(State(bundle): State<Arc<BundleHost>>, caller: Caller, body: Bytes) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    upload::sweep_stale(&bundle.data_dir(), STALE_AFTER).await;
    let body = json_body(&body);
    let source = match bundle_source(&bundle, &body).await {
        Ok(source) => source,
        Err(err) => return bundle_error(&err),
    };
    match plan_of(&bundle, source.file()).await {
        Ok(mut answer) => {
            answer.insert("source".into(), source.json());
            json_response(200, &Value::Object(answer))
        }
        Err(err) => bundle_error(&err),
    }
}

/// `POST /api/import`: starts the import in the background and answers 202 with the job.
async fn start(State(bundle): State<Arc<BundleHost>>, caller: Caller, body: Bytes) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let body = json_body(&body);
    let Some(name) = body.get("name").and_then(Value::as_str) else {
        return bundle_error(&BundleError::bad(
            "bad_input",
            "Give the new server a name.",
        ));
    };
    let name = name.to_string();
    if body.contains_key("ports") && !body.get("ports").is_some_and(Value::is_object) {
        return bundle_error(&BundleError::bad(
            "bad_input",
            "ports must be an object of port numbers.",
        ));
    }
    let wanted: BTreeMap<String, u16> = body
        .get("ports")
        .and_then(Value::as_object)
        .map(|ports| {
            ports
                .iter()
                .filter_map(|(k, v)| {
                    let n = v.as_u64()?;
                    Some((k.clone(), u16::try_from(n).ok()?))
                })
                .collect()
        })
        .unwrap_or_default();
    let source = match bundle_source(&bundle, &body).await {
        Ok(source) => source,
        Err(err) => return bundle_error(&err),
    };
    // The sweep goes by the file's age, so touching it keeps a bundle that is being imported from being swept mid-way.
    if let Source::Upload { file, .. } = &source {
        if let Ok(handle) = std::fs::OpenOptions::new().write(true).open(file) {
            let _ = handle.set_modified(SystemTime::now());
        }
    }
    if bundle.imports.busy() {
        return error_response(
            429,
            "An import is already running. Wait for it to finish.",
            Some("import_busy"),
        );
    }
    let job = Job {
        id: new_job_id(),
        status: Status::Importing,
        phase: None,
        name: Some(name.clone()),
        game: None,
        server: None,
        installing: false,
        warnings: Vec::new(),
        error: None,
        code: None,
        created_at: now_iso(),
        finished_at: None,
    };
    let answer = public(&job);
    let id = job.id.clone();
    bundle.imports.insert(job);
    let file = source.file().to_path_buf();
    let cleanup = match source {
        Source::Upload { id, .. } => Some(id),
        Source::Path { .. } => None,
    };
    tokio::spawn(run(bundle, id, file, name, wanted, cleanup));
    json_response(202, &answer)
}

/// `GET /api/import-jobs/:id`: the job, or 404.
async fn show(
    State(bundle): State<Arc<BundleHost>>,
    AxPath(id): AxPath<String>,
    caller: Caller,
) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let job = if is_job_id(&id) {
        bundle.imports.get(&id)
    } else {
        None
    };
    match job {
        Some(job) => json_response(200, &job),
        None => error_response(404, "No such job.", None),
    }
}

/// A bundle read for a plan: what the manifest holds, the name and ports the import would give, and the notes.
struct Planned {
    game: Option<String>,
    template_name: String,
    include: &'static str,
    source_name: String,
    name: String,
    name_taken: bool,
    ports: BTreeMap<String, u16>,
    conflicts: Vec<Value>,
    needs_download: bool,
    bytes: u64,
    secrets: bool,
    created_at: Option<String>,
    panel: Option<String>,
    warnings: Vec<String>,
}

/// What the page and the server list already hold: the names, the ports in use, and the reserved ports.
struct Taken {
    names: Vec<String>,
    ports: HashSet<u16>,
    reserved: HashSet<u16>,
}

async fn taken_of(bundle: &BundleHost) -> Taken {
    let servers = bundle.panel.content.servers.all().await;
    let mut names = Vec::new();
    let mut ports = HashSet::new();
    for server in &servers {
        if let Some(name) = server.get("name").and_then(Value::as_str) {
            names.push(name.to_string());
        }
        let mut keys: Vec<String> = PORT_KEYS.iter().map(|k| (*k).to_string()).collect();
        if let Some(template) = server.as_object().and_then(template_of) {
            keys.extend(template_port_keys(template));
        }
        for key in keys {
            if let Some(n) = server
                .get(&key)
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
            {
                ports.insert(n);
            }
        }
    }
    Taken {
        names,
        ports,
        reserved: reserved_ports(bundle).into_iter().collect(),
    }
}

/// Whether a port can be given to a new server: a usable number, not held by a server, reserved, or in use on this PC.
fn port_free(port: u16, taken: &Taken) -> bool {
    port >= 1024
        && !taken.ports.contains(&port)
        && !taken.reserved.contains(&port)
        && gp_platform::port_owners(&[port]).is_empty()
}

/// A name the panel would give the new server: the bundle's own, or the first `name (n)` that is free (Node's `freeName`).
fn free_name(base: &str, names: &[String]) -> String {
    let taken = |n: &str| {
        names
            .iter()
            .any(|x| x.trim().eq_ignore_ascii_case(n.trim()))
    };
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base} ({n})"))
        .find(|c| !taken(c))
        .unwrap_or_else(|| base.to_string())
}

/// The ports a new server of a template gets: the bundle's own where they are free, else the next free ones (Node's `choosePorts`).
/// Returns the chosen ports and the changes from what the bundle held, each with what holds the port.
fn choose_ports(
    template: &Value,
    wanted: &BTreeMap<String, u16>,
    taken: &Taken,
) -> (BTreeMap<String, u16>, Vec<Value>) {
    let keys = template_port_keys(template);
    let mut suggested = BTreeMap::new();
    let mut used_here: HashSet<u16> = HashSet::new();
    for key in &keys {
        let start = u32::from(
            template_port_default(template, key)
                .unwrap_or(1024)
                .max(1024),
        );
        for candidate in start..=65535 {
            let Ok(port) = u16::try_from(candidate) else {
                break;
            };
            if port_free(port, taken) && !used_here.contains(&port) {
                used_here.insert(port);
                suggested.insert(key.clone(), port);
                break;
            }
        }
    }
    let mut picked = BTreeMap::new();
    let mut claimed: HashSet<u16> = HashSet::new();
    for key in &keys {
        let value = wanted.get(key).copied();
        let usable =
            value.is_some_and(|v| v >= 1024 && port_free(v, taken) && !claimed.contains(&v));
        let chosen = match value {
            Some(v) if usable => v,
            _ => suggested.get(key).copied().unwrap_or(0),
        };
        claimed.insert(chosen);
        picked.insert(key.clone(), chosen);
    }
    let mut conflicts = Vec::new();
    for key in &keys {
        let Some(value) = wanted.get(key).copied() else {
            continue;
        };
        if picked.get(key).copied() == Some(value) {
            continue;
        }
        let owner = if taken.reserved.contains(&value) {
            "a port reserved in Settings"
        } else if taken.ports.contains(&value) {
            "a server of this panel"
        } else {
            "another program on this PC"
        };
        conflicts.push(json!({ "key": key, "port": value, "owner": owner }));
    }
    (picked, conflicts)
}

/// Reads a bundle for a plan: the manifest, checked, and the name and ports it would get.
async fn read_plan(bundle: &BundleHost, file: &Path) -> Result<Planned, BundleError> {
    let path = file.to_path_buf();
    let info =
        tokio::task::spawn_blocking(move || gp_bundle::inspect(&path, &catalog(panel_version())))
            .await
            .map_err(|_| generic_failure("import_failed"))??;
    let manifest = info.manifest;
    let template = templates()
        .iter()
        .find(|t| template_id(t).as_deref() == Some(manifest.game.as_str()))
        .ok_or_else(|| generic_failure("import_failed"))?;
    let source_name = match manifest
        .source_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(text) => text.chars().take(100).collect(),
        None => "Imported server".to_string(),
    };
    let taken = taken_of(bundle).await;
    let name = free_name(&source_name, &taken.names);
    let (ports, conflicts) = choose_ports(template, &manifest.ports, &taken);
    let name_taken = taken
        .names
        .iter()
        .any(|x| x.trim().eq_ignore_ascii_case(source_name.trim()));
    Ok(Planned {
        game: template_id(template),
        template_name: template_name(template),
        include: if manifest.include == gp_bundle::Include::All {
            "all"
        } else {
            "saves"
        },
        source_name,
        name,
        name_taken,
        ports,
        conflicts,
        needs_download: manifest.include == gp_bundle::Include::Saves,
        bytes: info.bytes,
        secrets: manifest.secrets_included,
        created_at: manifest.created_at.clone(),
        panel: manifest.panel_version.clone(),
        warnings: info.warnings,
    })
}

/// Builds the plan's answer (Node's `planImport`, without the `source` field the route adds).
async fn plan_of(bundle: &BundleHost, file: &Path) -> Result<Map<String, Value>, BundleError> {
    let planned = read_plan(bundle, file).await?;
    let mut answer = Map::new();
    answer.insert("game".into(), json!(planned.game));
    answer.insert("gameName".into(), json!(planned.template_name));
    answer.insert("include".into(), json!(planned.include));
    answer.insert("sourceName".into(), json!(planned.source_name));
    answer.insert("name".into(), json!(planned.name));
    answer.insert("nameTaken".into(), json!(planned.name_taken));
    answer.insert("ports".into(), json!(planned.ports));
    answer.insert("portConflicts".into(), Value::Array(planned.conflicts));
    answer.insert("needsGameDownload".into(), json!(planned.needs_download));
    answer.insert("bytes".into(), json!(planned.bytes));
    answer.insert("secretsIncluded".into(), json!(planned.secrets));
    answer.insert("createdAt".into(), json!(planned.created_at));
    answer.insert("panelVersion".into(), json!(planned.panel));
    answer.insert("warnings".into(), json!(planned.warnings));
    Ok(answer)
}

/// The import's progress, as the job's phase text.
fn phase_text(progress: ImportProgress<'_>) -> &'static str {
    match progress {
        ImportProgress::Checking => "checking",
        ImportProgress::Extracting { .. } => "extracting",
        ImportProgress::Registering => "registering",
        ImportProgress::Done => "done",
    }
}

/// Runs one import in the background, then writes what it made into the stores. Any failure takes back what was made.
async fn run(
    bundle: Arc<BundleHost>,
    id: String,
    file: PathBuf,
    name: String,
    wanted: BTreeMap<String, u16>,
    upload_id: Option<String>,
) {
    let outcome = import_bundle(&bundle, &id, &file, &name, wanted).await;
    // The staged upload goes when the import ends, either way (a file given by path is never touched).
    if let Some(upload_id) = upload_id {
        upload::discard(&bundle.data_dir(), &upload_id).await;
    }
    match outcome {
        Ok(done) => {
            bundle.imports.update(&id, move |job| {
                job.status = Status::Ready;
                job.phase = Some("done");
                job.server = Some(done.server);
                job.game = done.game;
                job.installing = false;
                job.warnings = done.warnings;
                job.finished_at = Some(now_iso());
            });
            schedule_expiry(bundle.clone(), id.clone());
        }
        Err(err) => {
            let shown = err.code() != "import_failed";
            if !shown {
                tracing::error!("importing {name} failed: {}", err.message());
            }
            let message = if shown {
                err.message().to_string()
            } else {
                GENERIC_IMPORT_FAILURE.to_string()
            };
            let code = err.code().to_string();
            let for_job = message.clone();
            bundle.imports.update(&id, move |job| {
                job.status = Status::Failed;
                job.error = Some(for_job);
                job.code = Some(code);
                job.finished_at = Some(now_iso());
            });
            let who = if name.trim().is_empty() {
                "a bundle".to_string()
            } else {
                name.clone()
            };
            bundle.log(
                "server.bundle_import_failed",
                if name.trim().is_empty() {
                    None
                } else {
                    Some(name.as_str())
                },
                Level::Error,
                format!("Importing {who} failed: {message}"),
                None,
            );
            schedule_expiry(bundle.clone(), id.clone());
        }
    }
}

/// What a finished import reports to its job.
struct Done {
    server: String,
    game: Option<String>,
    warnings: Vec<String>,
}

/// Removes a finished job after [`JOB_EXPIRY`].
fn schedule_expiry(bundle: Arc<BundleHost>, id: String) {
    tokio::spawn(async move {
        tokio::time::sleep(JOB_EXPIRY).await;
        bundle.imports.forget(&id);
    });
}

/// The import itself: the crate builds the server's folder and settings, then the panel's stores take them.
async fn import_bundle(
    bundle: &Arc<BundleHost>,
    id: &str,
    file: &Path,
    name: &str,
    wanted: BTreeMap<String, u16>,
) -> Result<Done, BundleError> {
    let planned = read_plan(bundle, file).await?;
    let (servers_root, steam_cmd) = config_paths(bundle);
    let taken = taken_of(bundle).await;
    let suggested = {
        let template = templates()
            .iter()
            .find(|t| template_id(t) == planned.game)
            .ok_or_else(|| generic_failure("import_failed"))?;
        let (picked, _) = choose_ports(template, &BTreeMap::new(), &taken);
        picked
    };
    let policy_taken: HashSet<u16> = taken.ports.clone();
    let policy_reserved: HashSet<u16> = taken.reserved.clone();
    let is_free = Box::new(move |port: u16| {
        port >= 1024
            && !policy_taken.contains(&port)
            && !policy_reserved.contains(&port)
            && gp_platform::port_owners(&[port]).is_empty()
    });
    let validate = Box::new(|ports: &BTreeMap<String, u16>| {
        let mut seen = HashSet::new();
        if ports.values().all(|p| seen.insert(*p)) {
            Ok(())
        } else {
            Err("Two ports of this server are the same.".to_string())
        }
    });
    let plan = ImportPlan {
        catalog: catalog(panel_version()),
        name: name.to_string(),
        parent: servers_root,
        existing_names: taken.names.clone(),
        wanted_ports: wanted,
        ports: PortPolicy {
            suggested,
            is_free,
            validate,
        },
        steam_cmd_path: steam_cmd,
        free_bytes: Some(Box::new(|p: &Path| gp_backup::destinations::free_bytes(p))),
    };
    let path = file.to_path_buf();
    let progress_bundle = bundle.clone();
    let progress_id = id.to_string();
    let report = tokio::task::spawn_blocking(move || {
        gp_bundle::import(
            &path,
            &plan,
            &ImportLimits::default(),
            move |p: ImportProgress<'_>| {
                let text = phase_text(p);
                progress_bundle
                    .imports
                    .update(&progress_id, move |job| job.phase = Some(text));
            },
        )
    })
    .await
    .map_err(|_| generic_failure("import_failed"))??;
    register(bundle, name, &planned, report).await
}

/// Writes an import's server into the stores, in Node's order. A failure takes back the server, its folder and what was
/// written with it.
async fn register(
    bundle: &Arc<BundleHost>,
    name: &str,
    planned: &Planned,
    report: ImportReport,
) -> Result<Done, BundleError> {
    let data = bundle.data_dir();
    let dest = report.dest.clone();
    let mut undo = Undo {
        bundle: bundle.clone(),
        name: name.to_string(),
        dest,
        schedules: Vec::new(),
        options: false,
        stored: false,
    };
    let mut warnings = report.warnings.clone();
    let made = bundle
        .panel
        .content
        .servers
        .add(Value::Object(report.server.clone()))
        .await;
    if made.is_err() {
        undo.run().await;
        return Err(generic_failure("import_failed"));
    }
    undo.stored = true;

    if write_options(&data, name, &report.options).is_err() {
        undo.run().await;
        return Err(generic_failure("import_failed"));
    }
    undo.options = true;

    if gp_install::auto_update::set_enabled(&auto_update_file(&data), name, report.auto_update)
        .is_err()
    {
        undo.run().await;
        return Err(generic_failure("import_failed"));
    }

    let locks = ModLocks::new(data.clone());
    let mut skipped_mods = 0usize;
    for entry in &report.mod_lock {
        match serde_json::from_value::<LockEntry>(entry.clone()) {
            Ok(lock_entry) => {
                if locks.add(name, lock_entry).is_err() {
                    undo.run().await;
                    return Err(generic_failure("import_failed"));
                }
            }
            Err(_) => skipped_mods += 1,
        }
    }
    if skipped_mods > 0 {
        warnings.push(format!(
            "{skipped_mods} mod(s) in the bundle's mod list were not valid, so they were skipped."
        ));
    }

    let mut skipped_tasks = 0usize;
    match bundle.panel.ops.scheduler.get() {
        Some(scheduler) => {
            for input in &report.schedules {
                match scheduler.add(input) {
                    Ok(view) => undo.schedules.push(view.task.id.clone()),
                    Err(_) => skipped_tasks += 1,
                }
            }
        }
        None => skipped_tasks = report.schedules.len(),
    }
    if skipped_tasks > 0 {
        warnings.push(format!(
            "{skipped_tasks} schedule(s) could not be set up on the new server, so they were skipped."
        ));
    }

    if report.needs_game_download {
        warnings.push(
            "Update the server to download the game: the import does not start the download."
                .to_string(),
        );
    }
    let game = planned.game.clone();
    bundle.log(
        "server.imported",
        Some(name),
        Level::Info,
        format!("Imported {name} ({}).", planned.template_name),
        Some(json!({ "game": game })),
    );
    Ok(Done {
        server: name.to_string(),
        game,
        warnings,
    })
}

/// What an import made, so a failure after the first write can take it back.
struct Undo {
    bundle: Arc<BundleHost>,
    name: String,
    dest: PathBuf,
    schedules: Vec<String>,
    options: bool,
    stored: bool,
}

impl Undo {
    /// Takes everything back, newest first. A step that fails is skipped, so the rest still run.
    async fn run(&mut self) {
        let scheduler = self.bundle.panel.ops.scheduler.get().cloned();
        if let Some(scheduler) = scheduler {
            for id in self.schedules.drain(..) {
                let _ = scheduler.remove(&id);
            }
        }
        if self.options {
            forget_options(&self.bundle.data_dir(), &self.name);
        }
        if self.stored {
            let _ = self.bundle.panel.content.servers.remove(&self.name).await;
        }
        let dest = self.dest.clone();
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(dest)).await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn names_get_a_number_when_taken() {
        let names = vec!["Ark".to_string(), "Ark (2)".to_string()];
        assert_eq!(free_name("Valheim", &names), "Valheim");
        assert_eq!(free_name("ark", &names), "ark (3)");
    }

    #[test]
    fn job_ids_are_checked_before_lookup() {
        assert!(is_job_id(&new_job_id()));
        assert!(!is_job_id("../../escape"));
    }
}
