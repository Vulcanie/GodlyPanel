//! Panel area: the server export jobs (ADR-017). `POST /api/server/:serverName/export` starts an export of a stopped server and
//! answers at once; `GET /api/export-jobs/:id` reads it; `GET /api/export-jobs/:id/download` sends the finished file once.
//! Ported from Node's `services/exportJobs.js`, the export routes of `routes/api.js` and `exportServer` in `serverBundle.js`
//! (its checks and the gathering of what the bundle holds). The archive itself is written by `gp_bundle::export`.
//!
//! The file waits in a temp folder of its own until it is downloaded once, after a failure, or after [`JOB_EXPIRY`]. Two exports
//! at most run at once across the panel, and one per server.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::{Path as AxPath, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use gp_backup::ports::{ConfigView, ServerGate};
use gp_bundle::{ExportOptions, ExportReport, ExportSpec, FolderSpec, Include};
use gp_process::ops::{BusyError, OpGuard};
use serde_json::{json, Map, Value};
use tokio_util::io::ReaderStream;

use super::bundle_common::{
    bundle_error, generic_failure, is_job_id, new_job_id, now_iso, slugify, stored_options,
    temp_child, template_of, template_port_keys, template_shared, BundleHost, JOB_EXPIRY,
    MAX_REMEMBERED,
};
use crate::content_routes::mods::target::template_of as mod_template_of;
use crate::panel::PanelHost;
use crate::routes::{error_response, json_body, json_response, require_admin, Caller};

/// The most exports that run at once across the panel.
const MAX_EXPORTING: usize = 2;
/// What the person sees when an export fails for a reason that is not theirs to see.
const GENERIC_FAILURE: &str = "The export failed. The panel's log has the details.";

/// One export's state. The file and its folder are kept out of what the page sees.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Exporting,
    Ready,
    Failed,
}

impl Status {
    fn text(self) -> &'static str {
        match self {
            Status::Exporting => "exporting",
            Status::Ready => "ready",
            Status::Failed => "failed",
        }
    }
}

#[derive(Clone)]
struct Job {
    id: String,
    server: String,
    include: &'static str,
    secrets: bool,
    status: Status,
    name: Option<String>,
    bytes: Option<u64>,
    error: Option<String>,
    created_at: String,
    finished_at: Option<String>,
    file: Option<PathBuf>,
    dir: Option<PathBuf>,
    taken: bool,
}

/// The export jobs, in the order they were made (the oldest first).
#[derive(Default)]
pub struct ExportJobs {
    jobs: Mutex<Vec<Job>>,
}

/// What a download needs: the file, its name and size.
pub struct Taken {
    file: PathBuf,
    name: String,
    bytes: u64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the page is allowed to see: no file, no folder.
fn public(job: &Job) -> Value {
    json!({
        "id": job.id,
        "server": job.server,
        "include": job.include,
        "secrets": job.secrets,
        "status": job.status.text(),
        "name": job.name,
        "bytes": job.bytes,
        "error": job.error,
        "createdAt": job.created_at,
        "finishedAt": job.finished_at,
    })
}

impl ExportJobs {
    fn get(&self, id: &str) -> Option<Value> {
        lock(&self.jobs).iter().find(|j| j.id == id).map(public)
    }

    fn exporting_for(&self, server: &str) -> bool {
        lock(&self.jobs)
            .iter()
            .any(|j| j.status == Status::Exporting && j.server == server)
    }

    fn exporting_count(&self) -> usize {
        lock(&self.jobs)
            .iter()
            .filter(|j| j.status == Status::Exporting)
            .count()
    }

    /// Adds a job and drops the oldest finished ones over the limit. Returns the folders that must be removed.
    fn insert(&self, job: Job) -> Vec<PathBuf> {
        let mut jobs = lock(&self.jobs);
        jobs.push(job);
        let mut dirs = Vec::new();
        let mut i = 0;
        while jobs.len() > MAX_REMEMBERED && i < jobs.len() {
            if jobs[i].status == Status::Exporting || jobs[i].taken {
                i += 1;
                continue;
            }
            let gone = jobs.remove(i);
            dirs.extend(gone.dir);
        }
        dirs
    }

    fn update(&self, id: &str, change: impl FnOnce(&mut Job)) {
        if let Some(job) = lock(&self.jobs).iter_mut().find(|j| j.id == id) {
            change(job);
        }
    }

    /// Removes a job. Returns its folder, which the caller removes. Safe to call twice.
    fn forget(&self, id: &str) -> Option<PathBuf> {
        let mut jobs = lock(&self.jobs);
        let at = jobs.iter().position(|j| j.id == id)?;
        let gone = jobs.remove(at);
        gone.dir
    }

    /// The finished file, once: only a ready job that is not taken yet gives one.
    fn take(&self, id: &str) -> Option<Taken> {
        let mut jobs = lock(&self.jobs);
        let job = jobs.iter_mut().find(|j| j.id == id)?;
        if job.status != Status::Ready || job.taken {
            return None;
        }
        job.taken = true;
        Some(Taken {
            file: job.file.clone()?,
            name: job.name.clone()?,
            bytes: job.bytes.unwrap_or(0),
        })
    }

    fn is_taken(&self, id: &str) -> bool {
        lock(&self.jobs).iter().any(|j| j.id == id && j.taken)
    }
}

/// Removes a folder. Errors are ignored: a folder that is already gone is the goal.
fn remove_dirs(dirs: Vec<PathBuf>) {
    for dir in dirs {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Forgets a job and removes its folder.
fn forget_and_clean(bundle: &BundleHost, id: &str) {
    if let Some(dir) = bundle.exports.forget(id) {
        remove_dirs(vec![dir]);
    }
}

/// The routes of the export jobs, merged in front of the 404.
pub fn routes(bundle: Arc<BundleHost>) -> Router {
    Router::new()
        .route("/api/server/{serverName}/export", post(start))
        .route("/api/export-jobs/{id}", get(show))
        .route("/api/export-jobs/{id}/download", get(download))
        .with_state(bundle)
}

/// Node's `router.param("serverName")` for the export: the server or a 404. (The error is the ready response.)
#[allow(clippy::result_large_err)]
async fn server_record(panel: &PanelHost, name: &str) -> Result<Map<String, Value>, Response> {
    match panel.content.servers.get(name).await {
        Some(Value::Object(map)) => Ok(map),
        _ => Err(error_response(404, "Server not found", None)),
    }
}

/// `POST /api/server/:serverName/export`: starts the export, answers 202 with the job.
async fn start(
    State(bundle): State<Arc<BundleHost>>,
    AxPath(name): AxPath<String>,
    caller: Caller,
    body: Bytes,
) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    if let Err(refused) = server_record(&bundle.panel, &name).await {
        return refused;
    }
    let body = json_body(&body);
    // An omitted value takes the default; a value of the wrong type (null included) is refused, not coerced.
    let include = body
        .get("include")
        .cloned()
        .unwrap_or_else(|| json!("saves"));
    let secrets = body.get("secrets").cloned().unwrap_or(Value::Bool(false));
    let include: &'static str = match include.as_str() {
        Some("saves") => "saves",
        Some("all") => "all",
        _ => {
            return bundle_error(&gp_bundle::BundleError::bad(
                "bad_input",
                "include must be saves or all.",
            ))
        }
    };
    let Some(secrets) = secrets.as_bool() else {
        return bundle_error(&gp_bundle::BundleError::bad(
            "bad_input",
            "secrets must be true or false.",
        ));
    };
    if bundle.exports.exporting_for(&name) {
        return error_response(
            409,
            &format!("{name} is already being exported."),
            Some("already_exporting"),
        );
    }
    if bundle.exports.exporting_count() >= MAX_EXPORTING {
        return error_response(
            429,
            "Two exports are already running. Wait for one to finish.",
            Some("too_many_exports"),
        );
    }
    // The server's lock is taken now, so a busy server is a 409 here and not a job that fails later.
    let guard = match bundle
        .panel
        .ops
        .locks
        .try_acquire(&name, "exporting a bundle")
    {
        Ok(guard) => guard,
        Err(BusyError { name, op }) => {
            return error_response(
                409,
                &format!("{name} is busy ({op}). Try again when it has finished."),
                Some("server_busy"),
            )
        }
    };
    let job = Job {
        id: new_job_id(),
        server: name.clone(),
        include,
        secrets,
        status: Status::Exporting,
        name: None,
        bytes: None,
        error: None,
        created_at: now_iso(),
        finished_at: None,
        file: None,
        dir: None,
        taken: false,
    };
    let answer = public(&job);
    let id = job.id.clone();
    let stale = bundle.exports.insert(job);
    remove_dirs(stale);
    tokio::spawn(run(bundle, id, name, guard, include, secrets));
    json_response(202, &answer)
}

/// Runs one export in the background. The server's lock is held until it ends.
async fn run(
    bundle: Arc<BundleHost>,
    id: String,
    name: String,
    guard: OpGuard,
    include: &'static str,
    secrets: bool,
) {
    let _guard = guard;
    let dir = temp_child("godlypanel-export-job-");
    let made = tokio::fs::create_dir_all(&dir).await;
    if made.is_err() {
        finish_failed(&bundle, &id, &name, generic_failure("archive_failed"));
        return;
    }
    let dir_for_job = dir.clone();
    bundle
        .exports
        .update(&id, move |job| job.dir = Some(dir_for_job));

    match export_server(&bundle, &name, include, secrets, &dir).await {
        Ok(report) => finish_ready(&bundle, &id, &name, include, secrets, report),
        Err(err) => {
            let _ = tokio::fs::remove_dir_all(&dir).await;
            bundle.exports.update(&id, |job| job.dir = None);
            finish_failed(&bundle, &id, &name, err);
        }
    }
}

/// Marks an export as ready, logs it. The file stays until it is downloaded or expires.
fn finish_ready(
    bundle: &Arc<BundleHost>,
    id: &str,
    name: &str,
    include: &str,
    secrets: bool,
    report: ExportReport,
) {
    let file_name = report
        .path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let bytes = report.bytes;
    bundle.exports.update(id, move |job| {
        job.status = Status::Ready;
        job.name = Some(file_name);
        job.bytes = Some(bytes);
        job.file = Some(report.path);
        job.finished_at = Some(now_iso());
    });
    bundle.log(
        "server.exported",
        Some(name),
        gp_process::activity::Level::Info,
        format!(
            "{name} was exported to a bundle ({include}, {} secrets).",
            if secrets { "with" } else { "without" }
        ),
        None,
    );
    schedule_expiry(bundle.clone(), id.to_string());
}

/// Marks an export as failed and logs it. A failure that is not the person's to see is replaced by a generic line.
fn finish_failed(bundle: &Arc<BundleHost>, id: &str, name: &str, err: gp_bundle::BundleError) {
    let shown = err.code() != "archive_failed";
    if !shown {
        tracing::error!("exporting {name} failed: {}", err.message());
    }
    let message = if shown {
        err.message().to_string()
    } else {
        GENERIC_FAILURE.to_string()
    };
    let for_job = message.clone();
    bundle.exports.update(id, move |job| {
        job.status = Status::Failed;
        job.error = Some(for_job);
        job.finished_at = Some(now_iso());
    });
    bundle.log(
        "server.export_failed",
        Some(name),
        gp_process::activity::Level::Error,
        format!("Exporting {name} failed: {message}"),
        None,
    );
    schedule_expiry(bundle.clone(), id.to_string());
}

/// Removes a finished job and its folder after [`JOB_EXPIRY`], unless its file is being sent.
fn schedule_expiry(bundle: Arc<BundleHost>, id: String) {
    tokio::spawn(async move {
        tokio::time::sleep(JOB_EXPIRY).await;
        if !bundle.exports.is_taken(&id) {
            if let Some(dir) = bundle.exports.forget(&id) {
                remove_dirs(vec![dir]);
            }
        }
    });
}

/// Gathers what the bundle holds for a server and writes it into `dir`. Every check of Node's `exportServer` is made here, in
/// Node's order, so a refusal reads the same. The archive is written off the async threads.
async fn export_server(
    bundle: &Arc<BundleHost>,
    name: &str,
    include: &str,
    secrets: bool,
    dir: &Path,
) -> Result<ExportReport, gp_bundle::BundleError> {
    use gp_bundle::BundleError;
    let panel = bundle.panel.clone();
    let record = match server_record(&panel, name).await {
        Ok(record) => record,
        Err(_) => return Err(BundleError::new("not_found", 404, "Server not found")),
    };
    let template = template_of(&record).ok_or_else(|| {
        BundleError::bad(
            "unknown_game",
            "The panel doesn't know this game, so it can't be exported.",
        )
    })?;
    // Checked before the removal rules, so a server sharing its folder with another is named as sharing it.
    let install = record
        .get("installDir")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let norm = normalize_dir(&install);
    let all = panel.content.servers.all().await;
    let shared = all.iter().any(|s| {
        s.get("name").and_then(Value::as_str) != Some(name)
            && s.get("installDir")
                .and_then(Value::as_str)
                .is_some_and(|d| !d.is_empty() && normalize_dir(d) == norm)
    });
    if template_shared(template) || shared {
        return Err(BundleError::bad(
            "shared_install",
            "This game's servers share one install, so only a server in a folder of its own can be exported.",
        ));
    }
    // Only a server the panel made, in a folder of its own, may be exported (Node's planRemoval rule).
    let own = record.get("source").and_then(Value::as_str) == Some("created")
        && !install.trim().is_empty();
    if !own {
        return Err(BundleError::bad(
            "not_exportable",
            "Only a server the panel created, in a folder of its own, can be exported. ",
        ));
    }
    if !panel.ops.gate.is_fully_stopped(name).await {
        return Err(BundleError::new(
            "server_running",
            409,
            "Stop the server first, so its files are copied in one piece.",
        ));
    }
    // Saves are downloaded again on import, so the game has to be one the panel can download again.
    let app = record
        .get("updateAppId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if include == "saves" && app.is_empty() {
        return Err(BundleError::bad(
            "saves_unsupported",
            "This game can't be downloaded again, so export everything instead.",
        ));
    }

    let include_kind = if include == "all" {
        Include::All
    } else {
        Include::Saves
    };
    let mut spec_folders = Vec::new();
    let mut spec_files = Vec::new();
    let mut mods_folder = None;
    if include_kind == Include::Saves {
        let options = panel.ops.config.server_options(name);
        let view = panel.ops.view(name).await;
        if let Some(view) = view {
            let specs = gp_backup::specs::specs_for(&view, &options, &panel.ops.env).specs;
            for spec in specs.into_iter().filter(|s| s.exists) {
                if spec.is_directory {
                    spec_folders.push(FolderSpec {
                        path: spec.path,
                        exclude: spec.exclude,
                    });
                } else {
                    spec_files.push(spec.path);
                }
            }
        }
        let record_value = Value::Object(record.clone());
        let mods_template = mod_template_of(&record_value);
        if let Ok(path) =
            super::client_pack::mods_folder(name, mods_template, &record_value, &panel.content.dirs)
        {
            if path.is_dir() {
                mods_folder = Some(path);
            }
        }
    }

    let data_dir = bundle.data_dir();
    let mut ports = std::collections::BTreeMap::new();
    for key in template_port_keys(template) {
        if let Some(port) = record
            .get(&key)
            .and_then(Value::as_u64)
            .and_then(|n| u16::try_from(n).ok())
        {
            ports.insert(key, port);
        }
    }
    let schedules: Vec<Map<String, Value>> = match panel.ops.scheduler.get() {
        Some(sched) => sched
            .list()
            .iter()
            .filter_map(|view| match view.to_value() {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .filter(|map| {
                map.get("servers")
                    .and_then(Value::as_array)
                    .is_some_and(|list| list.iter().any(|s| s.as_str() == Some(name)))
            })
            .collect(),
        None => Vec::new(),
    };
    let auto_update =
        gp_install::auto_update::read_settings(&super::bundle_common::auto_update_file(&data_dir))
            .get(name)
            .and_then(Value::as_bool)
            == Some(true);
    let mod_lock = gp_mods::lock::ModLocks::new(data_dir.clone())
        .read(name)
        .iter()
        .filter_map(|entry| serde_json::to_value(entry).ok())
        .collect();

    let spec = ExportSpec {
        record,
        game: super::bundle_common::template_id(template).unwrap_or_default(),
        shared_install: template_shared(template),
        exportable: true,
        running: false,
        include: include_kind,
        secrets,
        panel_version: super::bundle_common::panel_version().to_string(),
        folders: spec_folders,
        files: spec_files,
        mods_folder,
        ports,
        options: Some(stored_options(&data_dir, name)),
        schedules,
        auto_update,
        mod_lock,
    };
    let file_name = format!(
        "{}-{}.gpserver",
        non_empty_slug(name),
        chrono::Local::now().format("%Y%m%d")
    );
    let out = dir.join(file_name);
    let options = ExportOptions {
        free_bytes: Some(Box::new(|p: &Path| gp_backup::destinations::free_bytes(p))),
    };
    let joined =
        tokio::task::spawn_blocking(move || gp_bundle::export(&spec, &out, &options)).await;
    match joined {
        Ok(result) => result,
        Err(_) => Err(generic_failure("archive_failed")),
    }
}

/// Node's `slugify(name) || "server"`.
fn non_empty_slug(name: &str) -> String {
    let slug = slugify(name);
    if slug.is_empty() {
        "server".to_string()
    } else {
        slug
    }
}

/// A folder's path as Node compares them: resolved, no trailing slash, lower case.
fn normalize_dir(path: &str) -> String {
    path.trim_end_matches(['\\', '/']).to_ascii_lowercase()
}

/// `GET /api/export-jobs/:id`: the job, or 404.
async fn show(
    State(bundle): State<Arc<BundleHost>>,
    AxPath(id): AxPath<String>,
    caller: Caller,
) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let job = if is_job_id(&id) {
        bundle.exports.get(&id)
    } else {
        None
    };
    match job {
        Some(job) => json_response(200, &job),
        None => error_response(404, "No such job.", None),
    }
}

/// Removes the download's folder once the file has been sent (or the send failed), and forgets the job.
struct Cleanup {
    bundle: Arc<BundleHost>,
    id: String,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(dir) = self.bundle.exports.forget(&self.id) {
            remove_dirs(vec![dir]);
        }
    }
}

/// `GET /api/export-jobs/:id/download`: the finished file, once. The job and its folder go after the download.
async fn download(
    State(bundle): State<Arc<BundleHost>>,
    AxPath(id): AxPath<String>,
    caller: Caller,
) -> Response {
    if let Err(refused) = require_admin(&caller) {
        return refused;
    }
    let taken = if is_job_id(&id) {
        bundle.exports.take(&id)
    } else {
        None
    };
    let Some(taken) = taken else {
        return error_response(
            404,
            "No export is ready to download, or it was already downloaded.",
            None,
        );
    };
    let file = match tokio::fs::File::open(&taken.file).await {
        Ok(file) => file,
        Err(_) => {
            forget_and_clean(&bundle, &id);
            return error_response(500, "Sending the export failed.", None);
        }
    };
    let cleanup = Cleanup {
        bundle: bundle.clone(),
        id: id.clone(),
    };
    let stream = tokio_stream::StreamExt::map(ReaderStream::new(file), move |chunk| {
        let _keep = &cleanup;
        chunk
    });
    let built = Response::builder()
        .status(200)
        .header(CONTENT_TYPE, "application/octet-stream")
        .header(
            CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", taken.name),
        )
        .header(CONTENT_LENGTH, taken.bytes.to_string())
        .body(Body::from_stream(stream));
    match built {
        Ok(response) => response,
        Err(_) => {
            forget_and_clean(&bundle, &id);
            error_response(500, "Sending the export failed.", None)
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn slug_follows_node() {
        assert_eq!(slugify("Export Source"), "export-source");
        assert_eq!(slugify("  ARK: Ragnarok!! "), "ark-ragnarok");
        assert_eq!(non_empty_slug("!!!"), "server");
    }

    #[test]
    fn job_ids_are_uuids() {
        let id = new_job_id();
        assert!(is_job_id(&id), "{id}");
        assert!(!is_job_id("not-a-job"));
        assert!(!is_job_id("00000000-0000-4000-8000-00000000000g"));
    }

    #[test]
    fn folders_compare_without_case_or_trailing_slash() {
        assert_eq!(
            normalize_dir("C:\\Games\\Ark\\"),
            normalize_dir("c:\\games\\ark")
        );
    }
}
