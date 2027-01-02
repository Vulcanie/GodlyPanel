//! Creating a game server: validation, consent, the per-name and per-port locks, the install (SteamCMD, a GitHub zip,
//! or a maker's website), the pack's configuration, and the registration in `servers.json`.
//!
//! Port of `src/server/services/serverCreationService.js` (`createServer`, `runJob`, `validateNewServer`,
//! `installWithRetries`) with the ADR-013 fixes: a reservation of the name and the ports is taken before anything is
//! written, so two creations of one name or port cannot both pass; a job can be cancelled (SteamCMD is stopped through
//! [`steamcmd`]); a failed or cancelled job removes the folder it created (never one that was there before); and the
//! entry reaches `servers.json` only after the install has been confirmed.
//!
//! The network and SteamCMD are behind [`Downloader`] and [`SteamRunner`], so the flows are tested with fakes.

use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gp_archive::Limits;
use gp_fs::SafePath;
use gp_net::{Client, DownloadOpts};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

use crate::install_steps::{self, StepContext, StepError};
use crate::plan::{
    self, Implicit, LookupError, PackPlan, PlanError, WebFound, WebKind, WebSpec, CURRENT_OS,
    GITHUB_API_HOST, ZIP_DOWNLOAD_HOSTS,
};
use crate::prereq::{self, MsiUnpacker, PrereqEnv, PrereqOutcome, SignatureCheck};
use crate::servers_store::{ServerStore, StoreError};
use crate::steamcmd::{self, AppJob, CancelToken, JobKind, JobReport, RunOutput, SteamError};

/// The folder a download is kept in while it is checked (Node's `.godlypanel-download`).
const DOWNLOAD_SCRATCH: &str = ".godlypanel-download";
/// The folder marker written into a created server's folder (`MARKER_FILE` in serverRemoval.js).
pub const MARKER_FILE: &str = ".godlypanel-server.json";
/// Names an object already has (`name in Object.prototype`): refused as server names.
const OBJECT_NAMES: [&str; 13] = [
    "__proto__",
    "constructor",
    "prototype",
    "toString",
    "valueOf",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
];
/// Finished jobs older than this are forgotten (their snapshot stays on disk).
const JOB_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Most finished jobs kept in memory; the oldest go first. Running jobs are never dropped.
const FINISHED_JOB_CAP: usize = 100;
/// Log lines a job keeps for its snapshot.
const LOG_TAIL_LINES: usize = 200;
const STEP_NAMES: [&str; 3] = ["install", "configure", "register"];
const MIN_PORT: i64 = 1024;
const MAX_PORT: i64 = 65535;

/// A future that can be stored and awaited from any task.
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
/// What a pack needs beyond its own files and install steps. The panel supplies it: a modpack server is built from an
/// uploaded zip, with scripts the panel ships.
pub trait PackExtras: Send + Sync {
    /// Refuses a request before anything is made.
    fn check(&self, _pack_id: &str, _params: &Map<String, Value>) -> Result<(), String> {
        Ok(())
    }
    /// Finishes the new server's folder, and answers what the person should be warned about.
    fn finish(
        &self,
        _pack_id: String,
        _params: Map<String, Value>,
        _install_dir: PathBuf,
        _log: Log,
    ) -> BoxFut<'_, Result<Vec<String>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// For a panel with nothing to add.
pub struct NoExtras;

impl PackExtras for NoExtras {}

/// The pack's id, or nothing for a game that is not a pack.
fn pack_id(pack: Option<&Value>) -> &str {
    pack.and_then(|p| p.pointer("/game/id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// A line sink for the job log (and SteamCMD's output).
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

/// One download: what to fetch, where it may come from, what it must hash to, and the most bytes it may be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRequest {
    pub url: String,
    pub hosts: Vec<String>,
    pub dest: PathBuf,
    pub sha256: Option<String>,
    pub sha1: Option<String>,
    pub max_bytes: u64,
}

/// What a finished download wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloaded {
    pub bytes: u64,
    /// SHA-256 of the file, lower-case hex.
    pub sha256: String,
}

/// Network access for the creation flows. Errors are the message to show.
pub trait Downloader: Send + Sync {
    /// GET a JSON document from one of `hosts`.
    fn get_json(&self, url: String, hosts: Vec<String>) -> BoxFut<'_, Result<Value, String>>;
    /// The `Content-Length` of a HEAD request to one of `hosts`.
    fn head_length(&self, url: String, hosts: Vec<String>) -> BoxFut<'_, Result<u64, String>>;
    /// Download to `dest`, checked against the checksum and the cap.
    fn download(&self, req: DownloadRequest) -> BoxFut<'_, Result<Downloaded, String>>;
    /// Whether plain http to the loopback address is allowed (tests only).
    fn allows_http_loopback(&self) -> bool {
        false
    }
}

/// SteamCMD, for the creation flows and the Workshop steps. Errors and verdicts are SteamCMD's own.
pub trait SteamRunner: Send + Sync {
    /// Makes sure SteamCMD is there, runs the app job until SteamCMD confirms it, and returns the verdict.
    fn app_job(
        &self,
        job: AppJob,
        cancel: CancelToken,
        log: Log,
    ) -> BoxFut<'_, Result<JobReport, SteamError>>;
    /// Runs SteamCMD with `args` and returns its output.
    fn raw_run(
        &self,
        exe: PathBuf,
        args: Vec<String>,
        timeout: Duration,
        cancel: CancelToken,
    ) -> BoxFut<'_, Result<RunOutput, SteamError>>;
}

/// The guarded HTTPS client (gp-net) behind [`Downloader`]. Every request names the hosts it may use.
#[derive(Debug, Default, Clone, Copy)]
pub struct NetDownloader {
    loopback: bool,
}

impl NetDownloader {
    /// The panel's downloader: https only.
    pub fn new() -> Self {
        Self { loopback: false }
    }

    /// Tests only: lets plain http to 127.0.0.1 through, as gp-net's loopback mode does. The panel never uses it.
    pub fn loopback_for_tests() -> Self {
        Self { loopback: true }
    }

    fn client(&self, hosts: &[String]) -> Client {
        Client::builder()
            .allow_hosts(hosts)
            .allow_http_loopback(self.loopback)
            .build()
    }
}

impl Downloader for NetDownloader {
    fn get_json(&self, url: String, hosts: Vec<String>) -> BoxFut<'_, Result<Value, String>> {
        Box::pin(async move {
            self.client(&hosts)
                .get_json::<Value>(&url, &[])
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn head_length(&self, _url: String, _hosts: Vec<String>) -> BoxFut<'_, Result<u64, String>> {
        // gp-net has no HEAD request yet, so a Terraria server's size cannot be looked up by the real downloader.
        Box::pin(async {
            Err(
                "The size of the server can't be looked up: gp-net has no HEAD request yet."
                    .to_string(),
            )
        })
    }

    fn download(&self, req: DownloadRequest) -> BoxFut<'_, Result<Downloaded, String>> {
        Box::pin(async move {
            let client = self.client(&req.hosts);
            let opts = DownloadOpts {
                max_bytes: Some(req.max_bytes),
                sha256: req.sha256,
                sha1: req.sha1,
                ..DownloadOpts::default()
            };
            client
                .download_to_file(&req.url, &req.dest, opts)
                .await
                .map(|d| Downloaded {
                    bytes: d.bytes,
                    sha256: d.sha256,
                })
                .map_err(|e| e.to_string())
        })
    }

    fn allows_http_loopback(&self) -> bool {
        self.loopback
    }
}

/// SteamCMD through `steamcmd.rs`: the recorded program when it exists, else the managed copy (downloaded on first use).
pub struct SteamCmdRunner {
    managed: PathBuf,
    recorded: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    provisioner: steamcmd::Provisioner,
}

impl SteamCmdRunner {
    pub fn new(managed: PathBuf, recorded: Option<PathBuf>) -> Self {
        Self::live(managed, Arc::new(move || recorded.clone()))
    }

    /// The recorded program is asked for at each run, so a change in Settings counts at once.
    pub fn live(
        managed: PathBuf,
        recorded: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    ) -> Self {
        Self {
            managed,
            recorded,
            provisioner: steamcmd::Provisioner::new(steamcmd::Provisioner::default_client()),
        }
    }

    async fn program(&self, log: &Log) -> Result<PathBuf, SteamError> {
        if let Some(recorded) = (self.recorded)().filter(|p| p.is_file()) {
            return Ok(recorded);
        }
        let line_log = log.clone();
        self.provisioner
            .ensure(&self.managed, &move |m: &str| line_log(m))
            .await
    }
}

impl SteamRunner for SteamCmdRunner {
    fn app_job(
        &self,
        job: AppJob,
        cancel: CancelToken,
        log: Log,
    ) -> BoxFut<'_, Result<JobReport, SteamError>> {
        Box::pin(async move {
            let exe = self.program(&log).await?;
            let mut opts = steamcmd::JobOptions::new(steamcmd::DEFAULT_RUN_TIMEOUT);
            opts.run.cancel = cancel;
            let line_log = log.clone();
            opts.run.on_line = Some(Box::new(move |line: &str| line_log(line)));
            steamcmd::run_app_job(&exe, &job, &mut opts).await
        })
    }

    fn raw_run(
        &self,
        exe: PathBuf,
        args: Vec<String>,
        timeout: Duration,
        cancel: CancelToken,
    ) -> BoxFut<'_, Result<RunOutput, SteamError>> {
        Box::pin(async move {
            let mut opts = steamcmd::RunOptions::new(timeout);
            opts.cancel = cancel;
            steamcmd::run(&exe, &args, &mut opts).await
        })
    }
}

/// A GitHub release file (`zipInstall`): the repo, the exact file name, its size cap and what must be in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipSpec {
    pub repo: String,
    pub asset: String,
    pub max_bytes: u64,
    pub expect: Vec<String>,
}

/// Where a server's game files come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallSource {
    /// Nothing is downloaded (the files are already there, or the game needs none).
    None,
    /// SteamCMD: `+app_update <app_id>`, optionally on a beta branch and with a mod.
    Steam {
        app_id: u32,
        branch: Option<String>,
        mod_name: Option<String>,
        /// The pack's Linux server is its Windows one (run under Wine).
        linux_takes_windows: bool,
    },
    /// A file or zip from the maker's website.
    Web(WebSpec),
    /// The file of the latest GitHub release.
    Zip(ZipSpec),
}

/// A port a game takes: its key in the request (`port`, `queryPort`, `rconPort`) and the label shown in messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortDef {
    pub key: String,
    pub label: String,
}

/// The game a server is created from, as the caller resolved it (a pack, or a template the caller holds).
#[derive(Debug, Clone, PartialEq)]
pub struct ServerSpec {
    pub game_id: String,
    pub display_name: String,
    /// The game installs into a folder shared with its siblings (`sharedInstall`).
    pub shared: bool,
    /// The shared folder of a sibling server to reuse, when one exists.
    pub sibling_dir: Option<PathBuf>,
    pub ports: Vec<PortDef>,
    pub implicit_ports: Vec<Implicit>,
    pub requires_eula: bool,
    pub install: InstallSource,
    /// The pack, when the game has one. Its launch, stop and install steps come from it.
    pub pack: Option<Value>,
    /// The entry fields for a game without a pack (the caller builds them). Ignored for a pack.
    pub entry: Map<String, Value>,
}

impl ServerSpec {
    /// The spec of a pack game (`templateFromPack` in packTemplate.js, as far as creation needs it).
    pub fn from_pack(pack: &Value) -> Result<Self, PlanError> {
        let game = pack.get("game");
        let install = pack.get("install");
        let install_source = match plan::web_install_from_pack(pack)? {
            Some(web) => InstallSource::Web(web),
            None => match install.and_then(|i| i.get("steam_app_id")).and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
            }) {
                Some(app) => InstallSource::Steam {
                    app_id: u32::try_from(app)
                        .map_err(|_| PlanError("steam_app_id is too large.".into()))?,
                    branch: install
                        .and_then(|i| i.get("branch"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    linux_takes_windows: install
                        .and_then(|i| i.get("linux_depot"))
                        .and_then(Value::as_str)
                        == Some("windows"),
                    mod_name: install
                        .and_then(|i| i.get("update_mod"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                },
                None => InstallSource::None,
            },
        };
        let ports = pack
            .get("port")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|p| PortDef {
                        key: p
                            .get("key")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        label: p
                            .get("label")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            game_id: text(game.and_then(|g| g.get("id"))),
            display_name: text(game.and_then(|g| g.get("name"))),
            shared: plan::truthy(install.and_then(|i| i.get("shared"))),
            sibling_dir: None,
            ports,
            implicit_ports: plan::implicit_ports_from_pack(pack),
            requires_eula: plan::truthy(game.and_then(|g| g.get("requires_eula"))),
            install: install_source,
            pack: Some(pack.clone()),
            entry: Map::new(),
        })
    }
}

/// Whether the person has agreed to each download the creation would make.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Consent {
    pub steamcmd: bool,
    pub zip: bool,
    pub web: bool,
}

/// What the person asked for: the name, the folder, the ports and the settings, and what they agreed to.
#[derive(Debug, Clone, Default)]
pub struct CreateRequest {
    pub name: String,
    pub slug: Option<String>,
    /// The folder the server's folder goes into. None uses the panel's servers folder.
    pub install_parent: Option<PathBuf>,
    /// The form's values: ports under their keys, and the game's own settings.
    pub params: Map<String, Value>,
    pub consent: Consent,
    pub eula_accepted: bool,
}

/// Why a creation was refused before it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateErrorKind {
    /// The request is not usable as it is (a bad name, port, folder, or a download that is refused).
    Invalid,
    /// The name, the ports or the folder are already taken.
    Conflict,
    /// The person has not agreed to a download yet. `details` says what it is.
    NotAccepted,
}

/// A creation that was refused. `code` is the stable machine code for the NotAccepted cases.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateError {
    pub kind: CreateErrorKind,
    pub code: Option<&'static str>,
    pub message: String,
    pub details: Option<Value>,
}

impl CreateError {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            kind: CreateErrorKind::Invalid,
            code: None,
            message: message.into(),
            details: None,
        }
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self {
            kind: CreateErrorKind::Conflict,
            code: None,
            message: message.into(),
            details: None,
        }
    }

    fn not_accepted(code: &'static str, message: impl Into<String>, details: Value) -> Self {
        Self {
            kind: CreateErrorKind::NotAccepted,
            code: Some(code),
            message: message.into(),
            details: Some(details),
        }
    }
}

impl std::fmt::Display for CreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CreateError {}

/// Says who holds each port, given the servers in the store: the ports in their entries, what each game keeps beside its game
/// port, and the ports a script holds (Node's `portOwners`). The value is the people-readable owner, for the refusal.
#[derive(Clone)]
pub struct PortOwners(pub Arc<PortOwnersFn>);

/// The function behind [`PortOwners`].
pub type PortOwnersFn = dyn Fn(&[Value]) -> HashMap<u16, String> + Send + Sync;

impl std::fmt::Debug for PortOwners {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PortOwners")
    }
}

/// Reads the settings again, so a change in Settings (the servers folder, the reserved ports, SteamCMD's path) counts at once.
#[derive(Clone)]
pub struct ConfigSource(pub Arc<dyn Fn() -> CreationConfig + Send + Sync>);

impl std::fmt::Debug for ConfigSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConfigSource")
    }
}

/// Where the panel keeps what creation needs.
#[derive(Debug, Clone)]
pub struct CreationConfig {
    /// The folder a new server's folder goes into by default.
    pub servers_root: PathBuf,
    /// Job snapshots and logs (`data/jobs/creation`).
    pub jobs_dir: PathBuf,
    /// Where the managed SteamCMD lives.
    pub steamcmd_managed: PathBuf,
    /// The SteamCMD path set in Settings, if any.
    pub steamcmd_recorded: Option<PathBuf>,
    /// The panel's own port: a server may not use it.
    pub panel_port: u16,
    /// Ports reserved in Settings.
    pub reserved_ports: Vec<u16>,
    /// Who holds which port, when the caller knows more than the entries say. Without it only the entries' own ports count.
    pub port_owners: Option<PortOwners>,
    /// Where to read the settings afresh for each request; without it the values above are used as they are.
    pub refresh: Option<ConfigSource>,
}

impl CreationConfig {
    /// The settings as they are now.
    fn now(&self) -> CreationConfig {
        match &self.refresh {
            Some(source) => {
                let mut fresh = (source.0)();
                fresh.refresh = None;
                fresh
            }
            None => self.clone(),
        }
    }
}

/// The collaborators of a [`CreationManager`].
pub struct Deps {
    /// What a pack needs beyond its own files and steps.
    pub extras: Arc<dyn PackExtras>,
    pub store: Arc<ServerStore>,
    pub steam: Arc<dyn SteamRunner>,
    pub downloader: Arc<dyn Downloader>,
    pub signature: Arc<dyn SignatureCheck>,
    pub msi: Arc<dyn MsiUnpacker>,
    /// Whether the panel runs on Windows (the XNA prerequisite is only needed there).
    pub windows: bool,
}

/// One step of a job, as `GET /api/servers/create/:jobId` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepState {
    pub name: String,
    /// pending, running, done, skipped, failed or cancelled.
    pub status: String,
}

/// A creation job as the API shows it. The fields are Node's, plus the step list and the log tail.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSnapshot {
    pub job_id: String,
    /// queued, installing, downloading, configuring, done, error or cancelled.
    pub status: String,
    pub template: String,
    pub name: String,
    pub log_path: Option<String>,
    pub server_name: Option<String>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
    pub steps: Vec<StepState>,
    pub log_tail: Vec<String>,
    /// The entry as it was written to `servers.json`, once the job is done.
    pub server: Option<Value>,
}

/// Holds the name and ports of each job that is still creating a server.
#[derive(Default)]
struct Reservations {
    jobs: HashMap<String, Held>,
}

struct Held {
    name: String,
    ports: Vec<u16>,
}

impl Reservations {
    fn holds_name(&self, name: &str) -> bool {
        self.jobs.values().any(|h| h.name == name)
    }
}

struct JobRecord {
    snap: JobSnapshot,
    cancel: CancelToken,
    finished: Option<Instant>,
}

struct Inner {
    config: CreationConfig,
    extras: Arc<dyn PackExtras>,
    store: Arc<ServerStore>,
    steam: Arc<dyn SteamRunner>,
    downloader: Arc<dyn Downloader>,
    signature: Arc<dyn SignatureCheck>,
    msi: Arc<dyn MsiUnpacker>,
    windows: bool,
    jobs: StdMutex<HashMap<String, JobRecord>>,
    reservations: Mutex<Reservations>,
}

/// Creates servers as background jobs and reports their progress. Cheap to clone; clones share the jobs.
#[derive(Clone)]
pub struct CreationManager {
    inner: Arc<Inner>,
}

/// Why a running job stopped early.
#[derive(Debug)]
enum Stop {
    Cancelled,
    Failed(String),
}

fn failed(err: impl std::fmt::Display) -> Stop {
    Stop::Failed(err.to_string())
}

fn steam_stop(err: SteamError) -> Stop {
    match err {
        SteamError::Cancelled => Stop::Cancelled,
        other => Stop::Failed(other.to_string()),
    }
}

fn lookup_stop(err: LookupError) -> Stop {
    Stop::Failed(err.message().to_string())
}

fn lock<T>(m: &StdMutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits for `fut`, or stops when the job is cancelled first (the future is then dropped).
async fn until_cancelled<T>(cancel: &CancelToken, fut: impl Future<Output = T>) -> Result<T, Stop> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Stop::Cancelled),
        value = fut => Ok(value),
    }
}

/// What a job that finished left behind.
struct Done {
    name: String,
    warnings: Vec<String>,
    entry: Value,
}

/// A job's own handle on its log: every line goes to the log file and the snapshot's tail.
#[derive(Clone)]
struct LogSink {
    inner: Arc<Inner>,
    id: String,
    file: Option<Arc<StdMutex<fs::File>>>,
}

impl LogSink {
    fn line(&self, text: &str) {
        if let Some(file) = &self.file {
            let _ = writeln!(lock(file), "{text}");
        }
        let mut jobs = lock(&self.inner.jobs);
        if let Some(rec) = jobs.get_mut(&self.id) {
            rec.snap.log_tail.push(text.to_string());
            if rec.snap.log_tail.len() > LOG_TAIL_LINES {
                let excess = rec.snap.log_tail.len() - LOG_TAIL_LINES;
                rec.snap.log_tail.drain(..excess);
            }
        }
    }

    fn callback(&self) -> Log {
        let sink = self.clone();
        Arc::new(move |line: &str| sink.line(line))
    }
}

struct Job {
    id: String,
    spec: ServerSpec,
    /// The request's settings with the chosen ports, name, folder and SteamCMD path added (the Node `p`).
    params: Map<String, Value>,
    name: String,
    install_dir: PathBuf,
    /// The folder is a sibling's shared install; it is reused, never created or removed.
    reusing: bool,
    /// This job made the folder, so a failure may remove it.
    created_dir: bool,
    cancel: CancelToken,
    log: LogSink,
}

impl CreationManager {
    /// A manager over the given store and collaborators. Nothing is started until [`CreationManager::create`].
    pub fn new(config: CreationConfig, deps: Deps) -> Self {
        Self {
            inner: Arc::new(Inner {
                config,
                store: deps.store,
                steam: deps.steam,
                downloader: deps.downloader,
                signature: deps.signature,
                msi: deps.msi,
                extras: deps.extras,
                windows: deps.windows,
                jobs: StdMutex::new(HashMap::new()),
                reservations: Mutex::new(Reservations::default()),
            }),
        }
    }

    /// Checks the request, reserves the name and ports, and starts the job. Returns the job id; the install runs in the
    /// background and is followed with [`CreationManager::job`].
    pub async fn create(
        &self,
        spec: ServerSpec,
        req: CreateRequest,
    ) -> Result<String, CreateError> {
        let inner = &self.inner;
        check_params(&req.params)?;
        if req.name.contains(['\r', '\n', '\0']) {
            return Err(CreateError::invalid("\"name\" can't contain a line break."));
        }
        let name = req.name.trim().to_string();
        if name.is_empty() {
            return Err(CreateError::invalid("A server name is required."));
        }
        if OBJECT_NAMES.contains(&name.as_str()) {
            return Err(CreateError::invalid(format!(
                "\"{name}\" can't be used as a server name. Choose another."
            )));
        }
        let slug_source = req
            .slug
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&name);
        let slug = slugify(slug_source);
        if slug.is_empty() {
            return Err(CreateError::invalid(
                "The name needs at least one letter or digit.",
            ));
        }
        let reusing = spec.shared && spec.sibling_dir.is_some();
        let config = inner.config.now();
        let parent = match &req.install_parent {
            Some(p) if !p.as_os_str().is_empty() => p.clone(),
            _ => config.servers_root.clone(),
        };
        if let Some(web) = web_of(&spec) {
            validate_web_spec(web).map_err(CreateError::invalid)?;
        }

        // The lock: nothing below changes anything, and the reservation is taken before the store is read, so two
        // creations of one name or ports cannot both pass the checks.
        let mut reservations = inner.reservations.lock().await;
        if reservations.holds_name(&name) {
            return Err(CreateError::conflict(format!(
                "A server named \"{name}\" is already being created."
            )));
        }
        let existing = inner.store.all().await;
        if existing
            .iter()
            .any(|s| s.get("name").and_then(Value::as_str) == Some(name.as_str()))
        {
            return Err(CreateError::conflict(format!(
                "A server named \"{name}\" already exists."
            )));
        }
        let ports = read_ports(&spec, &req.params)?;
        let occupied = occupancy(&existing, &reservations, config.port_owners.as_ref());
        check_ports(
            &spec,
            &ports,
            config.panel_port,
            &config.reserved_ports,
            &occupied,
        )?;

        let steam_exe = steam_exe_of(inner);
        if matches!(spec.install, InstallSource::Steam { .. })
            && !reusing
            && !steamcmd_present(inner)
            && !req.consent.steamcmd
        {
            return Err(CreateError::not_accepted(
                "steamcmd-not-installed",
                "SteamCMD isn't installed yet. It's Valve's official tool for downloading game servers, and needs to be downloaded once.",
                Value::Null,
            ));
        }
        match &spec.install {
            InstallSource::Zip(zip) if !req.consent.zip => {
                let details = zip_consent(inner, zip).await?;
                let size = details
                    .get("sizeText")
                    .and_then(Value::as_str)
                    .map(|s| format!(", {s}"))
                    .unwrap_or_default();
                return Err(CreateError::not_accepted(
                    "zip-download-not-accepted",
                    format!(
                        "{} is downloaded from GitHub ({}, the file {}{size}) and checked against the checksum GitHub publishes for it. Nothing is downloaded until you agree.",
                        spec.display_name, zip.repo, zip.asset
                    ),
                    details,
                ));
            }
            InstallSource::Web(web) if !req.consent.web => {
                let (message, details) = web_consent(inner, web).await?;
                return Err(CreateError::not_accepted(
                    "web-download-not-accepted",
                    message,
                    details,
                ));
            }
            _ => {}
        }
        if spec.requires_eula && !req.eula_accepted {
            return Err(CreateError::invalid(
                "A Minecraft server can only be created once you accept Mojang's EULA (https://aka.ms/MinecraftEULA). Tick the box to accept it.",
            ));
        }
        inner
            .extras
            .check(pack_id(spec.pack.as_ref()), &req.params)
            .map_err(CreateError::invalid)?;

        let install_dir = if reusing {
            spec.sibling_dir.clone().unwrap_or_default()
        } else {
            parent.join(&slug)
        };
        let created_dir = if reusing {
            false
        } else {
            prepare_folder(&parent, &install_dir, &slug)?
        };

        let job_id = unique_job_id(inner, &slug);
        let mut held: Vec<u16> = ports.values().copied().collect();
        held.extend(implied_ports(&spec, &ports));
        reservations.jobs.insert(
            job_id.clone(),
            Held {
                name: name.clone(),
                ports: held,
            },
        );
        drop(reservations);

        let mut params = req.params.clone();
        for (key, port) in &ports {
            params.insert(key.clone(), Value::from(*port));
        }
        params.insert("name".into(), Value::String(name.clone()));
        params.insert("slug".into(), Value::String(slug.clone()));
        params.insert(
            "installDir".into(),
            Value::String(install_dir.to_string_lossy().into_owned()),
        );
        params.insert(
            "steamCmdExe".into(),
            Value::String(steam_exe.to_string_lossy().into_owned()),
        );

        let cancel = CancelToken::new();
        let log_path = inner.config.jobs_dir.join(format!("{job_id}.log"));
        let file = fs::create_dir_all(&inner.config.jobs_dir)
            .and_then(|()| {
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&log_path)
            })
            .ok()
            .map(|f| Arc::new(StdMutex::new(f)));
        let log = LogSink {
            inner: inner.clone(),
            id: job_id.clone(),
            file,
        };
        {
            let mut jobs = lock(&inner.jobs);
            prune_jobs(&mut jobs);
            jobs.insert(
                job_id.clone(),
                JobRecord {
                    snap: JobSnapshot {
                        job_id: job_id.clone(),
                        status: "queued".into(),
                        template: spec.game_id.clone(),
                        name: name.clone(),
                        log_path: Some(log_path.to_string_lossy().into_owned()),
                        server_name: None,
                        warnings: Vec::new(),
                        error: None,
                        steps: STEP_NAMES
                            .iter()
                            .map(|n| StepState {
                                name: (*n).to_string(),
                                status: "pending".into(),
                            })
                            .collect(),
                        log_tail: Vec::new(),
                        server: None,
                    },
                    cancel: cancel.clone(),
                    finished: None,
                },
            );
        }
        persist(inner, &job_id);

        let job = Job {
            id: job_id.clone(),
            spec,
            params,
            name,
            install_dir,
            reusing,
            created_dir,
            cancel,
            log,
        };
        tokio::spawn(run_job(inner.clone(), job));
        Ok(job_id)
    }

    /// The job's snapshot: memory first, then the copy kept on disk (so a finished job survives a restart).
    pub fn job(&self, job_id: &str) -> Option<JobSnapshot> {
        if !valid_job_id(job_id) {
            return None;
        }
        if let Some(rec) = lock(&self.inner.jobs).get(job_id) {
            return Some(rec.snap.clone());
        }
        let text =
            fs::read_to_string(self.inner.config.jobs_dir.join(format!("{job_id}.json"))).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Asks a running job to stop. SteamCMD is stopped and the partly made folder removed. Returns false when the job
    /// is unknown or has already finished.
    pub fn cancel(&self, job_id: &str) -> bool {
        let jobs = lock(&self.inner.jobs);
        match jobs.get(job_id) {
            Some(rec) if rec.finished.is_none() => {
                rec.cancel.cancel();
                true
            }
            _ => false,
        }
    }
}

fn steam_exe_of(inner: &Inner) -> PathBuf {
    let config = inner.config.now();
    config
        .steamcmd_recorded
        .clone()
        .unwrap_or_else(|| config.steamcmd_managed.clone())
}

fn steamcmd_present(inner: &Inner) -> bool {
    let config = inner.config.now();
    config.steamcmd_managed.is_file()
        || config
            .steamcmd_recorded
            .as_ref()
            .is_some_and(|p| p.is_file())
}

fn web_of(spec: &ServerSpec) -> Option<&WebSpec> {
    match &spec.install {
        InstallSource::Web(web) => Some(web),
        _ => None,
    }
}

async fn run_job(inner: Arc<Inner>, job: Job) {
    let outcome = execute(&inner, &job).await;
    match outcome {
        Ok(done) => {
            let warnings = done.warnings.clone();
            let name = done.name.clone();
            update(&inner, &job.id, |s| {
                s.status = "done".into();
                s.server_name = Some(name.clone());
                s.warnings = warnings.clone();
                s.server = Some(done.entry.clone());
                for step in &mut s.steps {
                    if step.status == "pending" {
                        step.status = "skipped".into();
                    }
                }
            });
            job.log.line(&format!(
                "Done. \"{}\" is live — no API restart needed.",
                done.name
            ));
            if !done.warnings.is_empty() {
                let n = done.warnings.len();
                job.log.line(&format!(
                    "WARNING: {n} {} your attention (a mod that could not be fetched, or a note about this game).",
                    if n == 1 { "thing needs" } else { "things need" }
                ));
            }
        }
        Err(stop) => {
            let (status, message, step_status) = match &stop {
                Stop::Cancelled => ("cancelled", None, "cancelled"),
                Stop::Failed(m) => ("error", Some(m.clone()), "failed"),
            };
            remove_partial_folder(&job);
            update(&inner, &job.id, |s| {
                s.status = status.into();
                s.error = message.clone();
                for step in &mut s.steps {
                    if step.status == "running" {
                        step.status = step_status.into();
                    }
                }
            });
            match &stop {
                Stop::Cancelled => job.log.line("Cancelled. The install was stopped."),
                Stop::Failed(m) => job.log.line(&format!("ERROR: {m}")),
            }
        }
    }
    {
        let mut jobs = lock(&inner.jobs);
        if let Some(rec) = jobs.get_mut(&job.id) {
            rec.finished = Some(Instant::now());
        }
    }
    persist(&inner, &job.id);
    inner.reservations.lock().await.jobs.remove(&job.id);
}

/// Removes the folder this job made, when it made one and it is still a real folder (not a link).
fn remove_partial_folder(job: &Job) {
    if !job.created_dir || job.reusing {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(&job.install_dir) else {
        return;
    };
    if meta.is_dir()
        && !meta.file_type().is_symlink()
        && fs::remove_dir_all(&job.install_dir).is_ok()
    {
        job.log.line(&format!(
            "Removed the partly made folder {}.",
            job.install_dir.display()
        ));
    }
}

async fn execute(inner: &Arc<Inner>, job: &Job) -> Result<Done, Stop> {
    if job.cancel.is_cancelled() {
        return Err(Stop::Cancelled);
    }
    if !job.reusing {
        fs::create_dir_all(&job.install_dir).map_err(failed)?;
    }
    set_step(inner, &job.id, "install", "running");
    install_phase(inner, job).await?;

    if job.cancel.is_cancelled() {
        return Err(Stop::Cancelled);
    }
    set_status(inner, &job.id, "configuring");
    set_step(inner, &job.id, "configure", "running");
    let steam_exe = steam_exe_of(inner);
    let (entry, warnings) = configure_phase(inner, job, &steam_exe).await?;

    if job.cancel.is_cancelled() {
        return Err(Stop::Cancelled);
    }
    set_step(inner, &job.id, "configure", "done");
    set_step(inner, &job.id, "register", "running");
    job.log.line(&format!("Registering \"{}\".", job.name));
    let record = inner
        .store
        .add(Value::Object(entry))
        .await
        .map_err(|e: StoreError| failed(e))?;
    set_step(inner, &job.id, "register", "done");
    Ok(Done {
        name: job.name.clone(),
        warnings,
        entry: record,
    })
}

/// The install: the reused shared folder, SteamCMD, a GitHub zip, or the maker's website. Confirmed before anything else.
async fn install_phase(inner: &Arc<Inner>, job: &Job) -> Result<(), Stop> {
    let dir = job.install_dir.as_path();
    if job.reusing {
        job.log.line(&format!(
            "Reusing existing shared install at {} — no reinstall needed.",
            dir.display()
        ));
        set_step(inner, &job.id, "install", "skipped");
        return Ok(());
    }
    match &job.spec.install {
        InstallSource::None => {
            set_step(inner, &job.id, "install", "skipped");
            return Ok(());
        }
        InstallSource::Steam {
            app_id,
            branch,
            mod_name,
            linux_takes_windows,
        } => {
            set_status(inner, &job.id, "installing");
            job.log.line(&format!(
                "Installing appid {app_id} to {} ...",
                dir.display()
            ));
            let app = AppJob {
                kind: JobKind::Install,
                app_id: *app_id,
                install_dir: Some(dir.to_path_buf()),
                branch: branch.clone(),
                mod_name: mod_name.clone(),
                validate: true,
                windows_files: *linux_takes_windows && CURRENT_OS == "linux",
            };
            inner
                .steam
                .app_job(app, job.cancel.clone(), job.log.callback())
                .await
                .map_err(steam_stop)?;
        }
        InstallSource::Zip(zip) => install_zip(inner, job, zip, dir).await?,
        InstallSource::Web(web) => install_web(inner, job, web, dir).await?,
    }
    set_step(inner, &job.id, "install", "done");
    Ok(())
}

/// The release file of a GitHub release, checked (`resolveRelease`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReleaseFound {
    tag: String,
    asset: String,
    size: u64,
    sha256: String,
    url: String,
}

async fn resolve_release(dl: &dyn Downloader, zip: &ZipSpec) -> Result<ReleaseFound, LookupError> {
    let url = format!(
        "https://{GITHUB_API_HOST}/repos/{}/releases/latest",
        zip.repo
    );
    let release = dl
        .get_json(url, vec![GITHUB_API_HOST.to_string()])
        .await
        .map_err(|e| {
            LookupError::Failed(format!(
                "GitHub couldn't be asked for the latest release of {}: {e}",
                zip.repo
            ))
        })?;
    let tag = text(release.get("tag_name"));
    if tag.is_empty() {
        return Err(LookupError::Failed(format!(
            "GitHub's answer for {} had no release in it.",
            zip.repo
        )));
    }
    if plan::truthy(release.get("draft")) || plan::truthy(release.get("prerelease")) {
        return Err(LookupError::Refused(format!(
            "The latest release of {} ({tag}) is marked as a draft or pre-release, so it was not used.",
            zip.repo
        )));
    }
    let asset = release
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|assets| {
            assets
                .iter()
                .find(|a| a.get("name").and_then(Value::as_str) == Some(zip.asset.as_str()))
        })
        .cloned()
        .ok_or_else(|| {
            LookupError::Refused(format!(
                "The latest release of {} ({tag}) has no file named {}, so nothing was installed.",
                zip.repo, zip.asset
            ))
        })?;
    let sha256 = sha256_from_digest(asset.get("digest").and_then(Value::as_str).unwrap_or_default()).ok_or_else(|| {
        LookupError::Refused(format!(
            "GitHub publishes no SHA-256 checksum for {} in {tag}, so the panel can't check the download and won't install it.",
            zip.asset
        ))
    })?;
    let size = asset
        .get("size")
        .and_then(Value::as_u64)
        .filter(|s| *s > 0)
        .ok_or_else(|| {
            LookupError::Refused(format!(
                "GitHub gave no usable size for {}, so it was not downloaded.",
                zip.asset
            ))
        })?;
    if size > zip.max_bytes {
        return Err(LookupError::Refused(format!(
            "{} is {}, more than the {} the panel allows for this download, so it was not downloaded.",
            zip.asset,
            describe_size(size),
            describe_size(zip.max_bytes)
        )));
    }
    let url = text(asset.get("browser_download_url"));
    if host_of(&url, false).is_none_or(|h| !ZIP_DOWNLOAD_HOSTS.iter().any(|allowed| *allowed == h))
    {
        return Err(LookupError::Refused(format!(
            "{} is offered at an address that is not GitHub's ({}), so it was not downloaded.",
            zip.asset,
            url.chars().take(80).collect::<String>()
        )));
    }
    Ok(ReleaseFound {
        tag,
        asset: zip.asset.clone(),
        size,
        sha256,
        url,
    })
}

/// The SHA-256 in a GitHub `digest` ("sha256:<hex>"), lower-case.
fn sha256_from_digest(digest: &str) -> Option<String> {
    let hex = digest.strip_prefix("sha256:")?;
    (hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| hex.to_ascii_lowercase())
}

/// What a GitHub zip consent says: the release's tag and size when GitHub answers, else just what and from where.
async fn zip_consent(inner: &Inner, zip: &ZipSpec) -> Result<Value, CreateError> {
    match resolve_release(inner.downloader.as_ref(), zip).await {
        Ok(found) => Ok(json!({
            "repo": zip.repo,
            "asset": zip.asset,
            "tag": found.tag,
            "size": found.size,
            "sizeText": describe_size(found.size),
        })),
        Err(LookupError::Refused(m)) => Err(CreateError::invalid(m)),
        Err(LookupError::Failed(_)) => Ok(json!({ "repo": zip.repo, "asset": zip.asset })),
    }
}

async fn install_zip(inner: &Arc<Inner>, job: &Job, zip: &ZipSpec, dir: &Path) -> Result<(), Stop> {
    job.log.line(&format!(
        "Installing {} from GitHub to {} ...",
        job.spec.display_name,
        dir.display()
    ));
    set_status(inner, &job.id, "downloading");
    job.log.line(&format!(
        "Asking GitHub for the latest release of {} ...",
        zip.repo
    ));
    let found = until_cancelled(&job.cancel, resolve_release(inner.downloader.as_ref(), zip))
        .await?
        .map_err(lookup_stop)?;
    job.log.line(&format!(
        "Found {}: {}, {}. GitHub publishes SHA-256 {}... for it.",
        found.tag,
        found.asset,
        describe_size(found.size),
        prefix(&found.sha256, 12)
    ));
    let scratch = dir.join(DOWNLOAD_SCRATCH);
    fs::create_dir_all(&scratch).map_err(failed)?;
    let result = zip_into(inner, job, zip, &found, dir, &scratch).await;
    let _ = fs::remove_dir_all(&scratch);
    result
}

async fn zip_into(
    inner: &Arc<Inner>,
    job: &Job,
    zip: &ZipSpec,
    found: &ReleaseFound,
    dir: &Path,
    scratch: &Path,
) -> Result<(), Stop> {
    let archive = scratch.join("download.zip");
    set_status(inner, &job.id, "downloading");
    job.log.line(&format!(
        "Downloading {} (https, GitHub hosts only) ...",
        found.url
    ));
    let got = until_cancelled(
        &job.cancel,
        inner.downloader.download(DownloadRequest {
            url: found.url.clone(),
            hosts: ZIP_DOWNLOAD_HOSTS
                .iter()
                .map(|h| (*h).to_string())
                .collect(),
            dest: archive.clone(),
            sha256: Some(found.sha256.clone()),
            sha1: None,
            max_bytes: found.size,
        }),
    )
    .await?
    .map_err(failed)?;
    check_size(got.bytes, found.size)?;
    job.log
        .line("Download finished and its SHA-256 matches the one GitHub publishes.");

    set_status(inner, &job.id, "installing");
    job.log.line("Checking the names inside the archive ...");
    extract_into(&archive, dir).map_err(Stop::Failed)?;
    check_no_links(dir).map_err(Stop::Failed)?;
    for file in &zip.expect {
        if !exists_inside(dir, file) {
            return Err(Stop::Failed(format!(
                "{} did not contain {file}, so this is not the server that was expected.",
                found.asset
            )));
        }
    }
    job.log
        .line(&format!("Installed {} of {}.", found.tag, zip.repo));
    Ok(())
}

async fn install_web(inner: &Arc<Inner>, job: &Job, web: &WebSpec, dir: &Path) -> Result<(), Stop> {
    let dl = inner.downloader.as_ref();
    job.log.line(&format!(
        "Installing {} from its maker's website to {} ...",
        web.label,
        dir.display()
    ));
    set_status(inner, &job.id, "downloading");
    job.log.line(&format!("Looking up {} ...", web.label));
    let found = until_cancelled(&job.cancel, plan::resolve_web(web, dl))
        .await?
        .map_err(lookup_stop)?;
    check_found(web, &found, dl.allows_http_loopback()).map_err(Stop::Failed)?;
    let host = host_of(&found.url, dl.allows_http_loopback()).unwrap_or_default();
    let published = published_name(&found);
    job.log.line(&format!(
        "Found {}: {} from {host}. {}",
        if found.version.is_empty() { web.label.as_str() } else { found.version.as_str() },
        describe_size(found.bytes),
        match published {
            Some(name) => format!("The maker publishes a {name} for it."),
            None => "The maker publishes no checksum for it, so the panel will show the one it computes.".into(),
        }
    ));
    let scratch = dir.join(DOWNLOAD_SCRATCH);
    fs::create_dir_all(&scratch).map_err(failed)?;
    let result = web_into(inner, job, web, &found, dir, &scratch).await;
    let _ = fs::remove_dir_all(&scratch);
    result
}

async fn web_into(
    inner: &Arc<Inner>,
    job: &Job,
    web: &WebSpec,
    found: &WebFound,
    dir: &Path,
    scratch: &Path,
) -> Result<(), Stop> {
    let downloaded = scratch.join(match web.kind {
        WebKind::Zip => "download.zip",
        WebKind::File { .. } => "download.bin",
    });
    set_status(inner, &job.id, "downloading");
    job.log.line(&format!(
        "Downloading {} (https, {} only) ...",
        found.url,
        web.hosts.join(", ")
    ));
    let got = until_cancelled(
        &job.cancel,
        inner.downloader.download(DownloadRequest {
            url: found.url.clone(),
            hosts: web.hosts.clone(),
            dest: downloaded.clone(),
            sha256: found.sha256.clone(),
            sha1: found.sha1.clone(),
            max_bytes: found.bytes,
        }),
    )
    .await?
    .map_err(failed)?;
    check_size(got.bytes, found.bytes)?;
    job.log.line(&match published_name(found) {
        Some(name) => format!(
            "Download finished and matches the {name} the maker publishes. SHA-256: {}",
            got.sha256
        ),
        None => format!(
            "Download finished. No checksum is published to compare with; its SHA-256 is {}",
            got.sha256
        ),
    });

    set_status(inner, &job.id, "installing");
    match &web.kind {
        WebKind::File { file_name } => {
            let target = SafePath::resolve(dir, file_name)
                .map_err(failed)?
                .into_abs();
            fs::rename(&downloaded, &target).map_err(failed)?;
            job.log.line(&format!("Installed {file_name}."));
        }
        WebKind::Zip => {
            job.log.line("Checking the names inside the archive ...");
            extract_into(&downloaded, dir).map_err(Stop::Failed)?;
            check_no_links(dir).map_err(Stop::Failed)?;
        }
    }

    let log_line = |m: &str| job.log.line(m);
    let env = PrereqEnv {
        downloader: inner.downloader.as_ref(),
        signature: inner.signature.as_ref(),
        msi: inner.msi.as_ref(),
        log: &log_line,
    };
    for extra in &web.extras {
        match prereq::install_extra(extra, dir, scratch, &env, inner.windows).await {
            Ok(PrereqOutcome::NotNeeded | PrereqOutcome::Installed { .. }) => {}
            Err(message) => return Err(Stop::Failed(message)),
        }
    }
    for file in &web.expect {
        if !exists_inside(dir, file) {
            return Err(Stop::Failed(format!(
                "{} did not contain {file}, so this is not the server that was expected.",
                web.label
            )));
        }
    }
    job.log.line(&format!(
        "Installed {}.",
        if found.version.is_empty() {
            web.label.as_str()
        } else {
            found.version.as_str()
        }
    ));
    Ok(())
}

fn published_name(found: &WebFound) -> Option<&'static str> {
    if found.sha1.is_some() {
        Some("SHA-1")
    } else if found.sha256.is_some() {
        Some("SHA-256")
    } else {
        None
    }
}

fn check_size(got: u64, want: u64) -> Result<(), Stop> {
    if got == want {
        Ok(())
    } else {
        Err(Stop::Failed(format!(
            "The download is {got} bytes but should be {want}, so it was deleted."
        )))
    }
}

/// Extracts an archive into `dest` (gp-archive checks every entry before it writes one).
fn extract_into(archive: &Path, dest: &Path) -> Result<(), String> {
    gp_archive::extract(archive, dest, &Limits::default(), |_, _, _| {})
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Refuses a folder that holds a link: a server download never should.
fn check_no_links(dir: &Path) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            return Err(format!(
                "The download contained a link ({}), which a server download never should, so the install was stopped.",
                entry.file_name().to_string_lossy()
            ));
        }
        if meta.is_dir() {
            check_no_links(&path)?;
        }
    }
    Ok(())
}

fn exists_inside(root: &Path, rel: &str) -> bool {
    SafePath::resolve(root, rel).is_ok_and(|p| p.abs().exists())
}

/// The configuration of a pack game and its entry (the Node `configure` phase), then the pack's install steps.
async fn configure_phase(
    inner: &Arc<Inner>,
    job: &Job,
    steam_exe: &Path,
) -> Result<(Map<String, Value>, Vec<String>), Stop> {
    let dir = job.install_dir.as_path();
    let mut warnings: Vec<String> = Vec::new();
    let mut entry = match &job.spec.pack {
        None => {
            let mut entry = job.spec.entry.clone();
            // The chosen ports go under their own keys (`port`, `queryPort`, `rconPort`), as the Node entries have them.
            for port in &job.spec.ports {
                if let Some(value) = job.params.get(&port.key) {
                    entry.insert(port.key.clone(), value.clone());
                }
            }
            entry.insert("name".into(), Value::String(job.name.clone()));
            entry.insert(
                "installDir".into(),
                Value::String(format!(
                    "{}{}",
                    dir.to_string_lossy(),
                    std::path::MAIN_SEPARATOR
                )),
            );
            entry
        }
        Some(pack) => {
            let layout = pack
                .get("install")
                .and_then(|i| i.get("layout_root"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let install_root = plan::join_rel(dir, &layout);
            let pack = &gp_games::for_os(pack, CURRENT_OS);
            let plan =
                plan::plan_pack(pack, &job.params, &install_root, CURRENT_OS).map_err(failed)?;
            write_config_files(pack, &plan, &layout, dir, job)?;
            let script = write_start_script(pack, &plan, &layout, &install_root, dir, job)?;
            warnings.extend(plan.warnings.iter().cloned());
            let finished = inner.extras.finish(
                pack_id(Some(pack)).to_string(),
                job.params.clone(),
                dir.to_path_buf(),
                job.log.callback(),
            );
            warnings.extend(finished.await.map_err(failed)?);
            let mut entry = plan::pack_entry(
                pack,
                &plan,
                &job.params,
                dir,
                &layout,
                &steam_exe.to_string_lossy(),
            )
            .map_err(failed)?;
            if let Some(script) = script {
                entry.insert(
                    "startScriptPath".into(),
                    Value::String(script.to_string_lossy().into_owned()),
                );
            }
            run_pack_steps(
                inner,
                job,
                &plan,
                &install_root,
                steam_exe,
                &mut warnings,
                entry,
            )
            .await?
        }
    };
    if !job.spec.shared {
        write_marker(&job.name, dir, job);
    }
    if entry.get("name").is_none() {
        entry.insert("name".into(), Value::String(job.name.clone()));
    }
    Ok((entry, warnings))
}

fn write_config_files(
    pack: &Value,
    plan: &PackPlan,
    layout: &str,
    dir: &Path,
    job: &Job,
) -> Result<(), Stop> {
    let files = gp_games::build_config_files(pack, &plan.values)
        .map_err(|e| Stop::Failed(e.message().to_string()))?;
    for file in files {
        let rel = if layout.is_empty() {
            file.path.clone()
        } else {
            format!("{layout}/{}", file.path)
        };
        let target = SafePath::resolve(dir, &rel).map_err(failed)?.into_abs();
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(failed)?;
        }
        fs::write(&target, file.content).map_err(failed)?;
        job.log
            .line(&format!("Writing config file: {}", target.display()));
    }
    Ok(())
}

/// The server's start script: the launch written out, for the Launch options page and for starting by hand. Written
/// when the pack's entry has one, under a name of the panel's own: the pack's name may be a file the game ships
/// (`startdedicated.bat`), and servers that share an install would otherwise share one script.
fn write_start_script(
    pack: &Value,
    plan: &PackPlan,
    layout: &str,
    install_root: &Path,
    dir: &Path,
    job: &Job,
) -> Result<Option<PathBuf>, Stop> {
    if pack
        .get("entry")
        .and_then(|e| e.get("start_script"))
        .is_none()
    {
        return Ok(None);
    }
    let slug = match slugify(&job.name) {
        slug if slug.is_empty() => "server".to_string(),
        slug => slug,
    };
    // Two names can give one slug, so the first free number is taken.
    let mut number = 1;
    let target = loop {
        let file = if number == 1 {
            format!("GodlyPanel_{slug}.bat")
        } else {
            format!("GodlyPanel_{slug}_{number}.bat")
        };
        let rel = if layout.is_empty() {
            file
        } else {
            format!("{layout}/{file}")
        };
        let target = SafePath::resolve(dir, &rel).map_err(failed)?.into_abs();
        if !target.exists() {
            break target;
        }
        number += 1;
    };
    let cwd = Path::new(&plan.launch.cwd)
        .strip_prefix(install_root)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let text = gp_games::start_script(
        &job.name,
        &plan.exe_template,
        &cwd,
        &plan.launch.env,
        &plan.launch.argv,
    );
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(failed)?;
    }
    fs::write(&target, text).map_err(failed)?;
    job.log
        .line(&format!("Writing start script: {}", target.display()));
    Ok(Some(target))
}

/// The pack's install steps and launch. A pack that cannot run its steps (or waits for a generated secret) keeps its
/// entry without the pack's launch, as Node does.
#[allow(clippy::too_many_arguments)]
async fn run_pack_steps(
    inner: &Arc<Inner>,
    job: &Job,
    plan: &PackPlan,
    install_root: &Path,
    steam_exe: &Path,
    warnings: &mut Vec<String>,
    mut entry: Map<String, Value>,
) -> Result<Map<String, Value>, Stop> {
    if !plan.secrets_pending.is_empty() {
        job.log.line(&format!(
            "Pack launch not used: {} would be generated separately from the script.",
            plan.secrets_pending.join(", ")
        ));
        return Ok(entry);
    }
    let collected: StdMutex<Vec<String>> = StdMutex::new(Vec::new());
    let log_line = |m: &str| job.log.line(m);
    let warn_line = |m: &str| lock(&collected).push(m.to_string());
    let ctx = StepContext {
        steamcmd_exe: Some(steam_exe.to_path_buf()),
        runner: inner.steam.as_ref(),
        cancel: job.cancel.clone(),
        log: &log_line,
        warn: &warn_line,
    };
    let result = install_steps::run_install_steps(&plan.steps, install_root, &ctx).await;
    warnings.extend(lock(&collected).drain(..));
    match result {
        Ok(_) => {
            entry.insert("launch".into(), plan.launch.to_entry_json());
            if let Some(stop) = &plan.stop {
                if let Value::Object(map) = stop.to_json() {
                    for (k, v) in map {
                        entry.insert(k, v);
                    }
                }
            }
            job.log.line("Launch recorded from the game pack.");
            Ok(entry)
        }
        Err(StepError::Cancelled) => Err(Stop::Cancelled),
        Err(err) => {
            job.log.line(&format!("Pack launch not used: {err}"));
            Ok(entry)
        }
    }
}

fn write_marker(name: &str, dir: &Path, job: &Job) {
    let marker = json!({
        "name": name,
        "createdAt": now_iso(),
        "note": "Created by GodlyPanel. Safe to leave; the panel checks it before deleting this folder.",
    });
    let text = serde_json::to_string_pretty(&marker).unwrap_or_default();
    if let Err(err) = fs::write(dir.join(MARKER_FILE), text) {
        job.log
            .line(&format!("Couldn't write the folder marker: {err}"));
    }
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

// ---- checks -----------------------------------------------------------------------------------------------------

/// Refuses line breaks and NUL in text, and anything that is not text or a number (`createServer`'s first checks).
fn check_params(params: &Map<String, Value>) -> Result<(), CreateError> {
    for (key, value) in params {
        match value {
            Value::String(s) if s.contains(['\r', '\n', '\0']) => {
                return Err(CreateError::invalid(format!(
                    "\"{key}\" can't contain a line break."
                )));
            }
            Value::Object(_) | Value::Array(_) => {
                return Err(CreateError::invalid(format!(
                    "\"{key}\" has to be text or a number."
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

fn number_of(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn port_label(spec: &ServerSpec, key: &str) -> String {
    spec.ports
        .iter()
        .find(|p| p.key == key)
        .map_or_else(|| key.to_string(), |p| p.label.clone())
}

/// The ports the request gives, each a whole number from 1024 to 65535.
fn read_ports(
    spec: &ServerSpec,
    params: &Map<String, Value>,
) -> Result<BTreeMapPorts, CreateError> {
    let mut out = BTreeMapPorts::new();
    for port in &spec.ports {
        let value = number_of(params.get(&port.key));
        match value {
            Some(v) if v.fract() == 0.0 && (MIN_PORT as f64..=MAX_PORT as f64).contains(&v) => {
                out.insert(port.key.clone(), v as u16);
            }
            _ => {
                return Err(CreateError::invalid(format!(
                    "{} must be a whole number from 1024 to 65535.",
                    port.label
                )));
            }
        }
    }
    Ok(out)
}

type BTreeMapPorts = std::collections::BTreeMap<String, u16>;

/// The ports a server takes next to its game port (`implicitPortsOf` applied to the game port).
fn implied_ports(spec: &ServerSpec, ports: &BTreeMapPorts) -> Vec<u16> {
    let Some(game) = ports.get("port") else {
        return Vec::new();
    };
    plan::implicit_ports_of(&spec.implicit_ports)
        .iter()
        .filter_map(|i| u16::try_from(u32::from(*game) + i.offset).ok())
        .collect()
}

/// Who holds each port: the servers in `servers.json` (their ports, and the port after the game port) and the jobs
/// still creating one.
fn occupancy(
    existing: &[Value],
    reservations: &Reservations,
    known: Option<&PortOwners>,
) -> HashMap<u16, String> {
    let mut owners: HashMap<u16, String> = HashMap::new();
    if let Some(known) = known {
        owners = (known.0)(existing);
    }
    for entry in existing.iter().filter(|_| known.is_none()) {
        let name = text(entry.get("name"));
        for key in ["port", "queryPort", "rconPort"] {
            if let Some(port) = entry
                .get(key)
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok())
            {
                owners.entry(port).or_insert_with(|| format!("\"{name}\""));
                if key == "port" {
                    if let Some(next) = port.checked_add(1) {
                        owners.entry(next).or_insert_with(|| {
                            format!("\"{name}\" (kept free next to its game port)")
                        });
                    }
                }
            }
        }
    }
    for held in reservations.jobs.values() {
        for port in &held.ports {
            owners
                .entry(*port)
                .or_insert_with(|| format!("\"{}\" (being created)", held.name));
        }
    }
    owners
}

/// The checks of a copy's `validateNewServer` (clone): the name, the port range and the port checks of a creation, against
/// the servers in the store only (a copy reserves nothing while it is checked).
pub fn check_copy(
    spec: &ServerSpec,
    name: &str,
    ports: &std::collections::BTreeMap<String, u16>,
    panel_port: u16,
    reserved: &[u16],
    existing: &[Value],
) -> Result<(), CreateError> {
    if OBJECT_NAMES.contains(&name) {
        return Err(CreateError::invalid(format!(
            "\"{name}\" can't be used as a server name. Choose another."
        )));
    }
    for key in ports.keys() {
        if !(MIN_PORT..=MAX_PORT).contains(&i64::from(ports[key])) {
            return Err(CreateError::invalid(format!(
                "{} must be a whole number from 1024 to 65535.",
                port_label(spec, key)
            )));
        }
    }
    let occupied = occupancy(existing, &Reservations::default(), None);
    check_ports(spec, ports, panel_port, reserved, &occupied)
}

/// The port checks of `validateNewServer`: range, the panel's and reserved ports, the server's own ports, the ports it
/// keeps free next to its game port, and anything another server or job holds.
fn check_ports(
    spec: &ServerSpec,
    ports: &BTreeMapPorts,
    panel_port: u16,
    reserved: &[u16],
    occupied: &HashMap<u16, String>,
) -> Result<(), CreateError> {
    for (key, port) in ports {
        let label = port_label(spec, key).to_lowercase();
        if *port == panel_port {
            return Err(CreateError::invalid(format!(
                "{port} is the port GodlyPanel itself uses, so {label} can't be {port}."
            )));
        }
        if reserved.contains(port) {
            return Err(CreateError::invalid(format!(
                "{port} is on the reserved list in Settings, so {label} can't use it."
            )));
        }
    }
    let mut seen: HashMap<u16, &str> = HashMap::new();
    for (key, port) in ports {
        if let Some(first) = seen.get(port) {
            return Err(CreateError::invalid(format!(
                "{} and {} are both {port}. Each needs its own port.",
                port_label(spec, first),
                port_label(spec, key)
            )));
        }
        seen.insert(*port, key.as_str());
    }
    if let Some(game) = ports.get("port") {
        let implicit = plan::implicit_ports_of(&spec.implicit_ports);
        let safe = u32::from(*game) + implicit.iter().map(|i| i.offset).max().unwrap_or(0) + 1;
        for item in &implicit {
            let port = u32::from(*game) + item.offset;
            if port > MAX_PORT as u32 {
                return Err(CreateError::invalid(format!(
                    "{} also needs port {port} (game port + {}, for {}), which doesn't exist. Choose a lower game port.",
                    spec.display_name, item.offset, item.label
                )));
            }
            let port = port as u16;
            if let Some((key, _)) = ports
                .iter()
                .find(|(k, v)| k.as_str() != "port" && **v == port)
            {
                let label = port_label(spec, key);
                let usage = if item.precaution == Some(true) {
                    format!(
                        "{} may use for a companion port, so it's kept free",
                        spec.display_name
                    )
                } else {
                    format!("{} uses for {}", spec.display_name, item.label)
                };
                return Err(CreateError::invalid(format!(
                    "{label} {port} is the game port + {}, which {usage}. Pick a different {} — {safe} or higher is safe.",
                    item.offset,
                    label.to_lowercase()
                )));
            }
            if let Some(owner) = occupied.get(&port) {
                return Err(CreateError::conflict(if item.precaution == Some(true) {
                    format!(
                        "{} keeps port {port} free next to the game port (game port + {}), and {owner} is already using it. Choose a different game port.",
                        spec.display_name, item.offset
                    )
                } else {
                    format!(
                        "{} also needs port {port} (game port + {}, for {}), and {owner} is already using it. Choose a different game port.",
                        spec.display_name, item.offset, item.label
                    )
                }));
            }
        }
    }
    for (key, port) in ports {
        if let Some(owner) = occupied.get(port) {
            return Err(CreateError::conflict(format!(
                "Port {port} ({}) is already used by {owner}.",
                port_label(spec, key)
            )));
        }
    }
    Ok(())
}

/// Checks the folder a new server goes into and says whether this job makes it (`inspectFolder`, and the folder itself).
fn prepare_folder(parent: &Path, install_dir: &Path, slug: &str) -> Result<bool, CreateError> {
    if !parent.is_absolute() {
        return Err(CreateError::invalid("The folder must be a full path."));
    }
    if !parent.is_dir() {
        return Err(CreateError::invalid(format!(
            "The folder {} doesn't exist.",
            parent.display()
        )));
    }
    match fs::read_dir(install_dir) {
        Ok(mut entries) => {
            if install_dir.is_dir() && entries.next().is_none() {
                Ok(false)
            } else {
                Err(CreateError::conflict(format!(
                    "A folder named \"{slug}\" is already in {}.",
                    parent.display()
                )))
            }
        }
        Err(_) => {
            if install_dir.exists() {
                Err(CreateError::conflict(format!(
                    "Something is already named \"{slug}\" in {}.",
                    parent.display()
                )))
            } else {
                Ok(true)
            }
        }
    }
}

/// `web_install` spec checks (`checkWebSpec`): the hosts, the file name, and the extras. A malformed one is a pack's mistake.
fn validate_web_spec(web: &WebSpec) -> Result<(), String> {
    if web.hosts.is_empty() || !web.hosts.iter().all(|h| is_host_name(h)) {
        return Err("webInstall.hosts must list the host names a download may come from.".into());
    }
    if let WebKind::File { file_name } = &web.kind {
        let plain = file_name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || "_.+-".contains(c))
            && file_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || " _.+-".contains(c));
        if !plain || file_name.contains("..") {
            return Err(format!(
                "webInstall.fileName must be a plain file name, not \"{file_name}\"."
            ));
        }
    }
    for extra in &web.extras {
        prereq::validate_extra(extra)?;
    }
    Ok(())
}

fn is_host_name(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    let bytes = h.as_bytes();
    !bytes.is_empty()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'.' || *b == b'-')
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
}

/// The host of an https address (or of a plain-http loopback address when `loopback` allows it), lower-case. None when
/// the address is not one of those, or carries credentials.
fn host_of(url: &str, loopback: bool) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let https = scheme.eq_ignore_ascii_case("https");
    if !https && !(loopback && scheme.eq_ignore_ascii_case("http")) {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('@') || authority.is_empty() {
        return None;
    }
    let host = match authority.rsplit_once(':') {
        Some((host, port)) => {
            if https && port != "443" {
                return None;
            }
            host
        }
        None => authority,
    };
    Some(host.to_ascii_lowercase())
}

/// The address a web resolver gave must be on the spec's hosts, with a size within the cap and checksums of the right
/// shape (`resolveWebDownload`). A refusal names the reason.
fn check_found(web: &WebSpec, found: &WebFound, loopback: bool) -> Result<(), String> {
    let on_list = host_of(&found.url, loopback).is_some_and(|h| web.hosts.contains(&h));
    if !on_list {
        return Err(format!(
            "{} is offered at an address that is not on the list this template trusts ({}), so it was not downloaded.",
            web.label,
            found.url.chars().take(80).collect::<String>()
        ));
    }
    if found.bytes == 0 {
        return Err(format!(
            "No usable size was given for {}, so it was not downloaded.",
            web.label
        ));
    }
    if found.bytes > web.max_bytes {
        return Err(format!(
            "{} is {}, more than the {} the panel allows for this download, so it was not downloaded.",
            web.label,
            describe_size(found.bytes),
            describe_size(web.max_bytes)
        ));
    }
    if let Some(sha1) = &found.sha1 {
        if sha1.len() != 40 || !sha1.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!(
                "The SHA-1 given for {} is not one, so it was not downloaded.",
                web.label
            ));
        }
    }
    if let Some(sha256) = &found.sha256 {
        if sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!(
                "The SHA-256 given for {} is not one, so it was not downloaded.",
                web.label
            ));
        }
    }
    Ok(())
}

/// What a web download asks to be agreed to: the message and its details (`createServer`'s web gate).
async fn web_consent(inner: &Inner, web: &WebSpec) -> Result<(String, Value), CreateError> {
    let dl = inner.downloader.as_ref();
    let mut details = json!({ "label": web.label });
    match plan::resolve_web(web, dl).await {
        Ok(found) => {
            check_found(web, &found, dl.allows_http_loopback()).map_err(CreateError::invalid)?;
            let host = host_of(&found.url, dl.allows_http_loopback()).unwrap_or_default();
            details["host"] = json!(host);
            details["version"] = json!(found.version);
            details["size"] = json!(found.bytes);
            details["sizeText"] = json!(describe_size(found.bytes));
            details["checksum"] = json!(published_name(&found));
        }
        Err(LookupError::Refused(m)) => return Err(CreateError::invalid(m)),
        Err(LookupError::Failed(_)) => {}
    }
    let extras: Vec<Value> = web
        .extras
        .iter()
        .map(|x| {
            json!({
                "label": x.label,
                "why": x.why,
                "host": host_of(&x.url, false).unwrap_or_default(),
                "size": x.bytes,
                "sizeText": describe_size(x.bytes),
                "signer": x.signer,
            })
        })
        .collect();
    if !extras.is_empty() {
        details["extras"] = Value::Array(extras.clone());
    }
    let host = details
        .get("host")
        .and_then(Value::as_str)
        .map(str::to_string);
    let size_text = details
        .get("sizeText")
        .and_then(Value::as_str)
        .map(|s| format!(" ({s})"));
    let checksum = details
        .get("checksum")
        .and_then(Value::as_str)
        .map(str::to_string);
    let extras_text: String = extras
        .iter()
        .map(|x| {
            let why = x.get("why").and_then(Value::as_str).unwrap_or_default();
            format!(
                " It also fetches {} ({}) from {}{}; the panel checks its checksum and its {} signature, and only unpacks it: nothing is installed on this PC.",
                x.get("label").and_then(Value::as_str).unwrap_or_default(),
                x.get("sizeText").and_then(Value::as_str).unwrap_or_default(),
                x.get("host").and_then(Value::as_str).unwrap_or_default(),
                if why.is_empty() { String::new() } else { format!(" ({why})") },
                x.get("signer").and_then(Value::as_str).unwrap_or_default(),
            )
        })
        .collect();
    let checksum_text = match (&checksum, &host) {
        (Some(name), _) => format!("The panel checks it against the {name} the maker publishes."),
        (None, Some(_)) => "The maker publishes no checksum for it, so it can't be checked; the panel shows the SHA-256 it computes.".to_string(),
        (None, None) => String::new(),
    };
    let message = format!(
        "{} is downloaded from {}{}. {checksum_text}{extras_text} Nothing is downloaded until you agree.",
        web.label,
        host.unwrap_or_else(|| web.hosts.first().cloned().unwrap_or_default()),
        size_text.unwrap_or_default(),
    );
    Ok((message, details))
}

// ---- job bookkeeping --------------------------------------------------------------------------------------------

fn update(inner: &Inner, job_id: &str, f: impl FnOnce(&mut JobSnapshot)) {
    {
        let mut jobs = lock(&inner.jobs);
        let Some(rec) = jobs.get_mut(job_id) else {
            return;
        };
        f(&mut rec.snap);
    }
    persist(inner, job_id);
}

fn set_status(inner: &Inner, job_id: &str, status: &str) {
    update(inner, job_id, |s| s.status = status.to_string());
}

fn set_step(inner: &Inner, job_id: &str, name: &str, status: &str) {
    update(inner, job_id, |s| {
        for step in &mut s.steps {
            if step.name == name {
                step.status = status.to_string();
            }
        }
    });
}

/// Writes the job's snapshot beside its log (best effort; the in-memory copy is the one that counts while it runs).
fn persist(inner: &Inner, job_id: &str) {
    let text = {
        let jobs = lock(&inner.jobs);
        match jobs.get(job_id) {
            Some(rec) => serde_json::to_string(&rec.snap).ok(),
            None => None,
        }
    };
    if let Some(text) = text {
        let _ = fs::create_dir_all(&inner.config.jobs_dir);
        let _ = fs::write(inner.config.jobs_dir.join(format!("{job_id}.json")), text);
    }
}

/// Forgets finished jobs past their time limit, and the oldest finished ones beyond the cap.
fn prune_jobs(jobs: &mut HashMap<String, JobRecord>) {
    let now = Instant::now();
    jobs.retain(|_, rec| rec.finished.is_none_or(|t| now.duration_since(t) < JOB_TTL));
    let mut finished: Vec<(Instant, String)> = jobs
        .iter()
        .filter_map(|(id, rec)| rec.finished.map(|t| (t, id.clone())))
        .collect();
    if finished.len() > FINISHED_JOB_CAP {
        finished.sort();
        let drop_count = finished.len() - FINISHED_JOB_CAP;
        for (_, id) in finished.into_iter().take(drop_count) {
            jobs.remove(&id);
        }
    }
}

/// `<slug>-<epoch ms>`, with a counter when that is taken (the shape the job route accepts).
fn unique_job_id(inner: &Inner, slug: &str) -> String {
    let base = format!("{slug}-{}", chrono::Utc::now().timestamp_millis());
    let jobs = lock(&inner.jobs);
    if !jobs.contains_key(&base) {
        return base;
    }
    let mut n = 2;
    loop {
        let id = format!("{base}-{n}");
        if !jobs.contains_key(&id) {
            return id;
        }
        n += 1;
    }
}

/// Only ids the panel makes are looked up (`^[a-z0-9-]+-\d+$`), so an id is never a path.
fn valid_job_id(id: &str) -> bool {
    match id.rsplit_once('-') {
        Some((left, right)) => {
            !left.is_empty()
                && left
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                && !right.is_empty()
                && right.chars().all(|c| c.is_ascii_digit())
        }
        None => false,
    }
}

/// Node's `slugify`: lower case, runs of other characters become one `-`, no `-` at the ends, at most 40 characters.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    out.trim_matches('-').chars().take(40).collect()
}

/// `describeSize`: "1.5 MB" or "240 KB".
pub fn describe_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        let kb = (bytes as f64 / 1024.0).round().max(1.0) as u64;
        format!("{kb} KB")
    }
}

fn prefix(s: &str, n: usize) -> &str {
    s.get(..n).unwrap_or(s)
}

fn text(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or_default().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_match_node() {
        assert_eq!(slugify("My Server!!"), "my-server");
        assert_eq!(slugify("  --A  B--  "), "a-b");
        assert_eq!(slugify("***"), "");
        assert_eq!(slugify(&"x".repeat(60)).len(), 40);
    }

    #[test]
    fn job_ids_must_look_like_ours() {
        assert!(valid_job_id("my-server-1700000000000"));
        assert!(!valid_job_id("../etc-1"));
        assert!(!valid_job_id("nodigits-"));
        assert!(!valid_job_id("UPPER-1"));
    }

    #[test]
    fn sizes_read_like_the_panel() {
        assert_eq!(describe_size(7_054_848), "6.7 MB");
        assert_eq!(describe_size(10), "1 KB");
    }

    #[test]
    fn hosts_are_read_from_https_addresses() {
        assert_eq!(
            host_of("https://Example.COM/a/b", false).as_deref(),
            Some("example.com")
        );
        assert_eq!(host_of("http://example.com/a", false), None);
        assert_eq!(
            host_of("http://127.0.0.1:9/a", true).as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(host_of("https://u@example.com/", false), None);
    }
}
