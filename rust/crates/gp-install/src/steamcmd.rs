//! SteamCMD: finding or downloading it, the command lines the panel uses, running it, reading its progress and
//! deciding whether a run really installed the game.
//!
//! Ports `src/server/services/steamCmdProvisioner.js`, the SteamCMD parts of `serverCreationService.js`
//! (`runSteamCmd`, `installWithRetries`), the argument building of `updateService.js`, and `util/steamBranch.js`.
//! Differences from Node, all in ADR-013 item 7: every run has a timeout, runs can be cancelled (the whole process tree
//! is ended), and an update gets the same verdict as a creation.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use gp_archive::{ArchiveError, Limits};
use gp_net::{Client, DownloadOpts, NetError};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::{mpsc, watch, Mutex};
use tokio::task::JoinHandle;

/// The one host SteamCMD is downloaded from (the official distribution point, pinned in code, as in Node).
pub const STEAM_CDN_HOST: &str = "steamcdn-a.akamaihd.net";
pub const WINDOWS_DOWNLOAD_URL: &str =
    "https://steamcdn-a.akamaihd.net/client/installer/steamcmd.zip";
pub const LINUX_DOWNLOAD_URL: &str =
    "https://steamcdn-a.akamaihd.net/client/installer/steamcmd_linux.tar.gz";

/// Longest a single install, update or validate run may take before its process tree is ended.
pub const DEFAULT_RUN_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// Longest the first-run self-bootstrap (`+quit`) may take. Node has no limit here.
pub const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Runs allowed for one install or update when SteamCMD asks for another run (Node: 3).
pub const MAX_ATTEMPTS: u32 = 3;
/// Bytes of SteamCMD output kept for the verdict: the end of the output, as Node reads the last 64 KB of its log.
pub const VERDICT_TAIL_BYTES: usize = 64 * 1024;
/// Smallest download accepted as an archive (Node's check).
const MIN_DOWNLOAD_BYTES: u64 = 1024;
/// Largest download accepted (SteamCMD is a few MB).
const MAX_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
/// A single output line longer than this is cut, so a program that never prints a newline cannot grow memory.
const MAX_LINE_BYTES: usize = 64 * 1024;

/// The SteamCMD program name on this platform.
pub fn exe_name() -> &'static str {
    if cfg!(windows) {
        "steamcmd.exe"
    } else {
        "steamcmd.sh"
    }
}

/// Where the managed copy lives: `<data>/tools/steamcmd/<exe>` (Node's `config.paths.steamCmdPath` default).
pub fn managed_exe(data_dir: &Path) -> PathBuf {
    data_dir.join("tools").join("steamcmd").join(exe_name())
}

/// The download URL for this platform.
pub fn download_url() -> &'static str {
    if cfg!(windows) {
        WINDOWS_DOWNLOAD_URL
    } else {
        LINUX_DOWNLOAD_URL
    }
}

/// The SteamCMD to run for a server: the path the server recorded when it exists, else the managed copy (Node's
/// `resolveSteamCmdFor`).
pub fn resolve_exe(recorded: Option<&Path>, managed: &Path) -> PathBuf {
    match recorded {
        Some(path) if path.is_file() => path.to_path_buf(),
        _ => managed.to_path_buf(),
    }
}

/// Failures of the SteamCMD layer. The display text is what the panel shows.
#[derive(Debug)]
pub enum SteamError {
    /// The download failed (host not allowed, HTTP error, size, and so on).
    Download(NetError),
    /// The downloaded bytes are not the archive SteamCMD ships (magic bytes or size).
    BadDownload(String),
    /// The archive could not be unpacked.
    Archive(ArchiveError),
    /// A file operation failed.
    Io(String),
    /// SteamCMD could not be started.
    Spawn(String),
    /// The run went past its time limit and its process tree was ended.
    TimedOut { after: Duration },
    /// The run was cancelled and its process tree was ended.
    Cancelled,
    /// The archive unpacked but did not contain the program.
    NotProduced(PathBuf),
    /// SteamCMD ran but did not confirm the install or update.
    Failed { message: String },
}

impl std::fmt::Display for SteamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Download(err) => write!(f, "Download failed: {err}"),
            Self::BadDownload(message) => f.write_str(message),
            Self::Archive(err) => write!(f, "{err}"),
            Self::Io(message) => f.write_str(message),
            Self::Spawn(message) => write!(f, "Couldn't start SteamCMD: {message}"),
            Self::TimedOut { after } => write!(
                f,
                "SteamCMD did not finish within {} minutes and was stopped.",
                after.as_secs() / 60
            ),
            Self::Cancelled => f.write_str("SteamCMD was cancelled and stopped."),
            Self::NotProduced(path) => {
                write!(f, "Extraction did not produce {}.", path.display())
            }
            Self::Failed { message } => f.write_str(message),
        }
    }
}

impl std::error::Error for SteamError {}

/// A cancellation flag that any clone can set and any task can await.
#[derive(Clone)]
pub struct CancelToken {
    tx: Arc<watch::Sender<bool>>,
}

impl CancelToken {
    pub fn new() -> Self {
        let (tx, _) = watch::channel(false);
        Self { tx: Arc::new(tx) }
    }

    /// Requests cancellation. Idempotent.
    pub fn cancel(&self) {
        self.tx.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }

    /// Completes once [`CancelToken::cancel`] has been called (immediately if it already has).
    pub async fn cancelled(&self) {
        let mut rx = self.tx.subscribe();
        let _ = rx.wait_for(|cancelled| *cancelled).await;
    }
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

/// One progress report from SteamCMD, for example `Update state (0x61) downloading, progress: 45.20 (123 / 456)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    /// The state word SteamCMD printed (`downloading`, `verifying install`, ...).
    pub phase: String,
    pub percent: f64,
    pub bytes_done: u64,
    pub bytes_total: u64,
}

/// Reads a progress report from one line of SteamCMD output. None for any other line.
pub fn parse_progress(line: &str) -> Option<Progress> {
    let rest = line.split("Update state (").nth(1)?;
    let after_state = &rest[rest.find(") ")? + 2..];
    let marker = ", progress: ";
    let comma = after_state.find(marker)?;
    let phase = after_state[..comma].trim().to_string();
    let tail = &after_state[comma + marker.len()..];
    let open = tail.find('(')?;
    let percent: f64 = tail[..open].trim().parse().ok()?;
    let inside = &tail[open + 1..];
    let inside = &inside[..inside.find(')')?];
    let (done, total) = inside.split_once('/')?;
    Some(Progress {
        phase,
        percent,
        bytes_done: done.trim().parse().ok()?,
        bytes_total: total.trim().parse().ok()?,
    })
}

/// A Steam beta branch name is accepted when it is 1 to 40 letters, digits, `.`, `_` or `-`. Anything else is dropped,
/// and the public branch is used (Node's `steamBranchArgs`).
pub fn valid_branch(raw: &str) -> Option<&str> {
    let ok = (1..=40).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    ok.then_some(raw)
}

/// The branch a server is on: its own when valid, else `public`.
pub fn effective_branch(raw: Option<&str>) -> &str {
    raw.and_then(valid_branch).unwrap_or("public")
}

/// `-beta <branch>` when the branch is valid, nothing otherwise.
pub fn steam_branch_args(raw: Option<&str>) -> Vec<String> {
    match raw.and_then(valid_branch) {
        Some(branch) => vec!["-beta".to_string(), branch.to_string()],
        None => Vec::new(),
    }
}

/// `+app_set_config <app> mod <name>` for games whose app holds several mods (Node's `steamModArgs`). A mod name that
/// is not a plain name is ignored.
pub fn steam_mod_args(app_id: u32, mod_name: Option<&str>) -> Vec<String> {
    match mod_name.and_then(valid_branch) {
        Some(name) => vec![
            "+app_set_config".to_string(),
            app_id.to_string(),
            "mod".to_string(),
            name.to_string(),
        ],
        None => Vec::new(),
    }
}

/// Whether a job installs a new server or updates one. Only the wording of failures differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Install,
    Update,
}

/// One `app_update` job: what Node's create and update flows ask SteamCMD for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppJob {
    pub kind: JobKind,
    pub app_id: u32,
    /// `+force_install_dir`. Creation always gives one; an update gives one when the server has an install folder.
    pub install_dir: Option<PathBuf>,
    /// The beta branch (`-beta`), if any. An invalid name is dropped.
    pub branch: Option<String>,
    /// The mod of a multi-mod app (`+app_set_config`), if any.
    pub mod_name: Option<String>,
    /// Ask SteamCMD to verify the files (Node always does).
    pub validate: bool,
    /// Fetch the Windows files on another system (a Windows-only server run under Wine).
    pub windows_files: bool,
}

impl AppJob {
    /// A job with Node's defaults: validate on, no branch, no mod.
    pub fn new(kind: JobKind, app_id: u32, install_dir: Option<PathBuf>) -> Self {
        Self {
            kind,
            app_id,
            install_dir,
            branch: None,
            mod_name: None,
            validate: true,
            windows_files: false,
        }
    }
}

/// The argument list for an install or update (Node: `serverCreationService.js:353-364`, `updateService.js:181-191`).
pub fn app_update_args(job: &AppJob) -> Vec<String> {
    let mut args = Vec::new();
    if job.windows_files {
        args.push("+@sSteamCmdForcePlatformType".to_string());
        args.push("windows".to_string());
    }
    if let Some(dir) = &job.install_dir {
        args.push("+force_install_dir".to_string());
        args.push(dir.to_string_lossy().into_owned());
    }
    args.extend(["+login".to_string(), "anonymous".to_string()]);
    args.extend(steam_mod_args(job.app_id, job.mod_name.as_deref()));
    args.extend(["+app_update".to_string(), job.app_id.to_string()]);
    args.extend(steam_branch_args(job.branch.as_deref()));
    if job.validate {
        args.push("validate".to_string());
    }
    args.push("+quit".to_string());
    args
}

/// The argument list for a build check (Node: `buildTracker.js:46-81`).
pub fn app_info_args(app_id: u32) -> Vec<String> {
    vec![
        "+login".to_string(),
        "anonymous".to_string(),
        "+app_info_update".to_string(),
        "1".to_string(),
        "+app_info_print".to_string(),
        app_id.to_string(),
        "+quit".to_string(),
    ]
}

/// The argument list for the first-run self-bootstrap (Node: `steamCmdProvisioner.js:61`).
pub fn bootstrap_args() -> Vec<String> {
    vec!["+quit".to_string()]
}

/// A callback that receives each output line.
pub type LineCallback<'a> = Box<dyn FnMut(&str) + Send + 'a>;
/// A callback that receives each progress report.
pub type ProgressCallback<'a> = Box<dyn FnMut(Progress) + Send + 'a>;

/// How one SteamCMD run is run: its limits, what it is cancelled by, and what is told about its output.
pub struct RunOptions<'a> {
    pub timeout: Duration,
    pub cancel: CancelToken,
    /// How many bytes of output are kept in the transcript (the end of it).
    pub transcript_limit: usize,
    /// Called for each output line, as it arrives (stdout and stderr alike).
    pub on_line: Option<LineCallback<'a>>,
    /// Called for each progress report.
    pub on_progress: Option<ProgressCallback<'a>>,
}

impl RunOptions<'_> {
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            cancel: CancelToken::new(),
            transcript_limit: VERDICT_TAIL_BYTES,
            on_line: None,
            on_progress: None,
        }
    }
}

/// What a finished run produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutput {
    /// None when the process was ended by a signal.
    pub exit_code: Option<i32>,
    /// The end of the output, one line per row.
    pub transcript: String,
}

/// Runs SteamCMD with `args` and returns when it exits.
///
/// Output is read as it arrives and handed to the callbacks. On timeout or cancellation the process and everything it
/// started are ended, and the matching error is returned. A run whose program exits but leaves a child holding its
/// output open is given five seconds to finish reporting, then its readers are dropped.
pub async fn run(
    exe: &Path,
    args: &[String],
    opts: &mut RunOptions<'_>,
) -> Result<RunOutput, SteamError> {
    if opts.cancel.is_cancelled() {
        return Err(SteamError::Cancelled);
    }
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| SteamError::Spawn(format!("{}: {err}", exe.display())))?;
    let pid = child.id();

    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let mut readers: Vec<JoinHandle<()>> = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        readers.push(spawn_reader(stdout, tx.clone()));
    }
    if let Some(stderr) = child.stderr.take() {
        readers.push(spawn_reader(stderr, tx.clone()));
    }
    drop(tx);

    let cancel = opts.cancel.clone();
    let deadline = tokio::time::sleep(opts.timeout);
    tokio::pin!(deadline);
    let cancelled = cancel.cancelled();
    tokio::pin!(cancelled);

    let mut transcript = Transcript::new(opts.transcript_limit);
    let mut readers_open = true;
    let exit = loop {
        tokio::select! {
            line = rx.recv(), if readers_open => match line {
                Some(line) => deliver(&line, &mut transcript, &mut opts.on_line, &mut opts.on_progress),
                None => readers_open = false,
            },
            status = child.wait() => break Some(status.map_err(|err| SteamError::Io(err.to_string()))?),
            _ = &mut deadline => break None,
            _ = &mut cancelled => break None,
        }
    };

    let Some(status) = exit else {
        kill_tree(pid).await;
        let _ = child.kill().await;
        for reader in &readers {
            reader.abort();
        }
        return Err(if cancel.is_cancelled() {
            SteamError::Cancelled
        } else {
            SteamError::TimedOut {
                after: opts.timeout,
            }
        });
    };

    // The program has exited. Collect what is still in the pipes, but do not wait long for a grandchild that holds them.
    let drain = async {
        while let Some(line) = rx.recv().await {
            deliver(
                &line,
                &mut transcript,
                &mut opts.on_line,
                &mut opts.on_progress,
            );
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), drain).await;
    for reader in &readers {
        reader.abort();
    }
    Ok(RunOutput {
        exit_code: status.code(),
        transcript: transcript.text,
    })
}

/// Ends a process and all its descendants. Synchronous work, so it runs on a blocking thread.
async fn kill_tree(pid: Option<u32>) {
    if let Some(pid) = pid {
        let _ = tokio::task::spawn_blocking(move || gp_platform::kill_tree(pid)).await;
    }
}

/// Sends every chunk of output as a line. A `\r` ends a line as well as `\n`, because SteamCMD redraws its progress
/// line with carriage returns. Partial lines longer than [`MAX_LINE_BYTES`] are cut.
fn spawn_reader<R>(mut stream: R, tx: mpsc::UnboundedSender<String>) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut chunk = [0u8; 8192];
        let mut pending: Vec<u8> = Vec::new();
        loop {
            let read = match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            for &byte in &chunk[..read] {
                if byte == b'\n' || byte == b'\r' || pending.len() >= MAX_LINE_BYTES {
                    if !pending.is_empty() {
                        let line = String::from_utf8_lossy(&pending).into_owned();
                        pending.clear();
                        if tx.send(line).is_err() {
                            return;
                        }
                    }
                    if byte != b'\n' && byte != b'\r' {
                        pending.push(byte);
                    }
                } else {
                    pending.push(byte);
                }
            }
        }
        if !pending.is_empty() {
            let _ = tx.send(String::from_utf8_lossy(&pending).into_owned());
        }
    })
}

fn deliver(
    line: &str,
    transcript: &mut Transcript,
    on_line: &mut Option<LineCallback<'_>>,
    on_progress: &mut Option<ProgressCallback<'_>>,
) {
    let line = line.trim_end();
    if line.is_empty() {
        return;
    }
    transcript.push(line);
    if let Some(callback) = on_line.as_mut() {
        callback(line);
    }
    if let Some(callback) = on_progress.as_mut() {
        if let Some(progress) = parse_progress(line) {
            callback(progress);
        }
    }
}

/// The end of the output, kept to a byte limit.
struct Transcript {
    text: String,
    limit: usize,
}

impl Transcript {
    fn new(limit: usize) -> Self {
        Self {
            text: String::new(),
            limit: limit.max(1),
        }
    }

    fn push(&mut self, line: &str) {
        self.text.push_str(line);
        self.text.push('\n');
        // Trim in batches, so the cost is not paid on every line.
        if self.text.len() > self.limit.saturating_mul(2) {
            let mut cut = self.text.len() - self.limit;
            while !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
        }
    }
}

/// What a run's output says about the install or update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Exit code 0 and SteamCMD's closing success line for this app.
    Success,
    /// SteamCMD asked for another run (first-run "Missing configuration", or the app-state error after an update job).
    Transient,
    /// Anything else. Carries the last error line SteamCMD printed, if it printed one.
    Failed { last_error: Option<String> },
}

/// Decides the outcome of one run, from its exit code and output.
///
/// Success needs exit code 0 and the closing line `Success! App '<id>' fully installed.` or `... already up to date.`
/// (case-insensitive). The creation flow and the update flow share this rule, so an update is no longer trusted on
/// exit code alone.
pub fn verdict(app_id: u32, transcript: &str, exit_code: Option<i32>) -> Verdict {
    if exit_code == Some(0) && has_success_line(app_id, transcript) {
        return Verdict::Success;
    }
    if is_transient(transcript) {
        return Verdict::Transient;
    }
    Verdict::Failed {
        last_error: last_error_line(transcript),
    }
}

fn has_success_line(app_id: u32, transcript: &str) -> bool {
    let lower = transcript.to_ascii_lowercase();
    let prefix = format!("success! app '{app_id}' ");
    lower.match_indices(&prefix).any(|(index, _)| {
        let rest = &lower[index + prefix.len()..];
        rest.starts_with("fully installed") || rest.starts_with("already up to date")
    })
}

fn is_transient(transcript: &str) -> bool {
    transcript.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("missing configuration")
            || (lower.starts_with("error! app '")
                && lower.contains("state is 0x")
                && lower.contains("after update job"))
    })
}

/// The last line SteamCMD printed as an error, without its `ERROR!`/`Error!` prefix.
fn last_error_line(transcript: &str) -> Option<String> {
    transcript
        .lines()
        .map(str::trim)
        .rfind(|line| line.to_ascii_lowercase().starts_with("error!"))
        .map(|line| line.get(6..).unwrap_or("").trim().to_string())
        .filter(|line| !line.is_empty())
}

/// Settings for [`run_app_job`].
pub struct JobOptions<'a> {
    pub run: RunOptions<'a>,
    /// Runs allowed when SteamCMD asks for another one.
    pub max_attempts: u32,
    /// Pause before the next run. Node waits not at all, so the default is zero.
    pub retry_delay: Duration,
}

impl JobOptions<'_> {
    pub fn new(timeout: Duration) -> Self {
        Self {
            run: RunOptions::new(timeout),
            max_attempts: MAX_ATTEMPTS,
            retry_delay: Duration::ZERO,
        }
    }
}

/// A confirmed install or update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobReport {
    /// Runs it took, from 1.
    pub attempts: u32,
    /// Exit code of the last run.
    pub exit_code: Option<i32>,
}

/// Runs an install or update until SteamCMD confirms it, retrying the transient cases up to `max_attempts` runs.
pub async fn run_app_job(
    exe: &Path,
    job: &AppJob,
    opts: &mut JobOptions<'_>,
) -> Result<JobReport, SteamError> {
    let args = app_update_args(job);
    let verb = match job.kind {
        JobKind::Install => "install",
        JobKind::Update => "update",
    };
    let cancel = opts.run.cancel.clone();
    let mut attempt: u32 = 1;
    loop {
        let output = run(exe, &args, &mut opts.run).await?;
        match verdict(job.app_id, &output.transcript, output.exit_code) {
            Verdict::Success => {
                return Ok(JobReport {
                    attempts: attempt,
                    exit_code: output.exit_code,
                });
            }
            Verdict::Transient if attempt < opts.max_attempts => {
                attempt += 1;
                if let Some(callback) = opts.run.on_line.as_mut() {
                    callback(&format!(
                        "SteamCMD needs another run after its first-time setup (run {attempt} of {}).",
                        opts.max_attempts
                    ));
                }
                if !opts.retry_delay.is_zero() {
                    tokio::select! {
                        _ = tokio::time::sleep(opts.retry_delay) => {}
                        _ = cancel.cancelled() => return Err(SteamError::Cancelled),
                    }
                }
            }
            Verdict::Transient => {
                return Err(SteamError::Failed {
                    message: format!(
                        "SteamCMD couldn't {verb} the game: it still reports a setup problem after {} runs. Check the log for the real error.",
                        opts.max_attempts
                    ),
                });
            }
            Verdict::Failed { last_error } => {
                let message = match last_error {
                    Some(line) => format!("SteamCMD couldn't {verb} the game: {line}"),
                    None => format!(
                        "SteamCMD finished without confirming the {verb} (exit code {}). Check the log for the real error.",
                        output
                            .exit_code
                            .map_or_else(|| "none".to_string(), |code| code.to_string())
                    ),
                };
                return Err(SteamError::Failed { message });
            }
        }
    }
}

/// The `Success!` check for downloads: magic bytes and size, as Node checks them before unpacking.
pub fn check_download(magic: [u8; 2], len: u64, linux: bool) -> Result<(), SteamError> {
    if len < MIN_DOWNLOAD_BYTES {
        return Err(SteamError::BadDownload(if linux {
            "Downloaded file is not a gzip archive.".to_string()
        } else {
            "Downloaded file is not a zip archive.".to_string()
        }));
    }
    let expected: [u8; 2] = if linux { [0x1f, 0x8b] } else { *b"PK" };
    if magic != expected {
        return Err(SteamError::BadDownload(if linux {
            "Downloaded file is not a gzip archive.".to_string()
        } else {
            "Downloaded file is not a zip archive.".to_string()
        }));
    }
    Ok(())
}

type LogFn = dyn Fn(&str) + Send + Sync;

/// Finds or installs the managed SteamCMD (Node's `ensureSteamCmd`). Concurrent callers share one install.
pub struct Provisioner {
    client: Client,
    lock: Mutex<()>,
}

impl Provisioner {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            lock: Mutex::new(()),
        }
    }

    /// The client this provisioner downloads with: https only, the Steam CDN host only.
    pub fn default_client() -> Client {
        Client::builder()
            .allow_hosts([STEAM_CDN_HOST])
            .download_timeout(Duration::from_secs(10 * 60))
            .build()
    }

    /// Returns the managed program, downloading and unpacking it first if it is not there. The first run of the new
    /// program (the self-bootstrap, `+quit`) gets [`BOOTSTRAP_TIMEOUT`] and its output goes to `log`.
    pub async fn ensure(&self, managed: &Path, log: &LogFn) -> Result<PathBuf, SteamError> {
        let _guard = self.lock.lock().await;
        if managed.is_file() {
            return Ok(managed.to_path_buf());
        }
        let dir = managed
            .parent()
            .ok_or_else(|| SteamError::Io("the SteamCMD path has no folder".to_string()))?
            .to_path_buf();
        std::fs::create_dir_all(&dir)
            .map_err(|err| SteamError::Io(format!("{}: {err}", dir.display())))?;

        let linux = !cfg!(windows);
        let url = download_url();
        log(&format!("Downloading SteamCMD from Valve ({url})..."));
        let archive = dir.join(if linux {
            "steamcmd_linux.tar.gz.download"
        } else {
            "steamcmd.zip.download"
        });
        let fetched = self
            .client
            .download_to_file(
                url,
                &archive,
                DownloadOpts {
                    max_bytes: Some(MAX_DOWNLOAD_BYTES),
                    ..DownloadOpts::default()
                },
            )
            .await;
        let unpacked = match fetched {
            Ok(_) => unpack(&archive, &dir, linux),
            Err(err) => Err(SteamError::Download(err)),
        };
        let _ = std::fs::remove_file(&archive);
        unpacked?;

        if !managed.is_file() {
            return Err(SteamError::NotProduced(managed.to_path_buf()));
        }
        make_executable(managed, linux)?;

        log("Running SteamCMD once to let it self-update (this takes a minute)...");
        let mut options = RunOptions::new(BOOTSTRAP_TIMEOUT);
        options.transcript_limit = 4096;
        options.on_line = Some(Box::new(|line: &str| log(line)));
        run(managed, &bootstrap_args(), &mut options).await?;
        log("SteamCMD is ready.");
        Ok(managed.to_path_buf())
    }
}

/// Unpacks a downloaded archive into `dir`: a zip on Windows, a `.tar.gz` on Linux. The result must hold the program.
fn unpack(archive: &Path, dir: &Path, linux: bool) -> Result<(), SteamError> {
    let mut file = std::fs::File::open(archive).map_err(|err| SteamError::Io(err.to_string()))?;
    let len = file
        .metadata()
        .map_err(|err| SteamError::Io(err.to_string()))?
        .len();
    let mut head = [0u8; 2];
    if len >= 2 {
        std::io::Read::read_exact(&mut file, &mut head)
            .map_err(|err| SteamError::Io(err.to_string()))?;
    }
    check_download(head, len, linux)?;
    let limits = Limits {
        overwrite: true,
        ..Limits::default()
    };
    gp_archive::extract(archive, dir, &limits, |_, _, _| {}).map_err(SteamError::Archive)?;
    Ok(())
}

#[cfg(unix)]
fn make_executable(path: &Path, linux: bool) -> Result<(), SteamError> {
    use std::os::unix::fs::PermissionsExt;
    if linux {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path, _linux: bool) -> Result<(), SteamError> {
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn progress_lines_parse() {
        let p =
            parse_progress("Update state (0x61) downloading, progress: 45.20 (123 / 456)").unwrap();
        assert_eq!(
            p,
            Progress {
                phase: "downloading".into(),
                percent: 45.2,
                bytes_done: 123,
                bytes_total: 456,
            }
        );
        let v = parse_progress(
            "Update state (0x81) verifying install, progress: 100.00 (1000000 / 1000000)",
        )
        .unwrap();
        assert_eq!(v.phase, "verifying install");
        assert_eq!(v.bytes_total, 1_000_000);
    }

    #[test]
    fn other_lines_are_not_progress() {
        assert!(parse_progress("Update state (0x3) reconfiguring, progress: x (1 / 2)").is_none());
        assert!(parse_progress("Success! App '1' fully installed.").is_none());
        assert!(parse_progress("Update state (0x61) downloading").is_none());
    }

    #[test]
    fn branches_are_validated_like_node() {
        assert_eq!(steam_branch_args(Some("evrima")), ["-beta", "evrima"]);
        assert_eq!(
            steam_branch_args(Some("beta_1.2-x")),
            ["-beta", "beta_1.2-x"]
        );
        assert!(steam_branch_args(Some("")).is_empty());
        assert!(steam_branch_args(Some("has space")).is_empty());
        assert!(steam_branch_args(Some(&"a".repeat(41))).is_empty());
        assert!(steam_branch_args(None).is_empty());
        assert_eq!(effective_branch(Some("bad name")), "public");
        assert_eq!(effective_branch(None), "public");
        assert_eq!(effective_branch(Some("evrima")), "evrima");
    }

    #[test]
    fn mod_args_only_for_plain_names() {
        assert_eq!(
            steam_mod_args(90, Some("cstrike")),
            ["+app_set_config", "90", "mod", "cstrike"]
        );
        assert!(steam_mod_args(90, Some("bad mod")).is_empty());
        assert!(steam_mod_args(90, None).is_empty());
    }

    #[test]
    fn create_and_update_argument_lists_match_node_order() {
        let mut job = AppJob::new(JobKind::Install, 896660, Some(PathBuf::from("C:\\srv")));
        job.branch = Some("beta".into());
        assert_eq!(
            app_update_args(&job),
            [
                "+force_install_dir",
                "C:\\srv",
                "+login",
                "anonymous",
                "+app_update",
                "896660",
                "-beta",
                "beta",
                "validate",
                "+quit"
            ]
        );
        let mut wine = AppJob::new(JobKind::Install, 2430930, None);
        wine.windows_files = true;
        assert_eq!(
            app_update_args(&wine)[..2],
            ["+@sSteamCmdForcePlatformType", "windows"]
        );
        let update = AppJob::new(JobKind::Update, 90, None);
        assert_eq!(
            app_update_args(&update),
            [
                "+login",
                "anonymous",
                "+app_update",
                "90",
                "validate",
                "+quit"
            ]
        );
        assert_eq!(
            app_info_args(90),
            [
                "+login",
                "anonymous",
                "+app_info_update",
                "1",
                "+app_info_print",
                "90",
                "+quit"
            ]
        );
    }

    #[test]
    fn success_needs_exit_zero_and_the_closing_line() {
        let ok = "Update state ...\nSuccess! App '896660' fully installed.\n";
        assert_eq!(verdict(896660, ok, Some(0)), Verdict::Success);
        assert_eq!(
            verdict(
                896660,
                "success! app '896660' already up to date.\n",
                Some(0)
            ),
            Verdict::Success
        );
        // A success line with a non-zero exit is not a success.
        assert!(matches!(
            verdict(896660, ok, Some(1)),
            Verdict::Failed { .. }
        ));
        // Another app's success line does not count.
        assert!(matches!(verdict(1, ok, Some(0)), Verdict::Failed { .. }));
        // Exit 0 with no closing line (the empty-steamapps case) is a failure.
        assert!(matches!(
            verdict(896660, "Loading...\n", Some(0)),
            Verdict::Failed { .. }
        ));
    }

    #[test]
    fn transient_cases_are_recognised() {
        assert_eq!(
            verdict(1, "Missing configuration\n", Some(8)),
            Verdict::Transient
        );
        assert_eq!(
            verdict(
                1,
                "Error! App '1' state is 0x202 after update job.\n",
                Some(6)
            ),
            Verdict::Transient
        );
    }

    #[test]
    fn failures_carry_the_last_error_line() {
        let text = "ERROR! Disk write failure (28)\nsomething\nERROR! Failed to load the app\n";
        assert_eq!(
            verdict(1, text, Some(1)),
            Verdict::Failed {
                last_error: Some("Failed to load the app".into())
            }
        );
        assert_eq!(
            verdict(1, "nothing useful\n", Some(1)),
            Verdict::Failed { last_error: None }
        );
    }

    #[test]
    fn download_checks_follow_node() {
        assert!(check_download(*b"PK", 4096, false).is_ok());
        assert!(check_download([0x1f, 0x8b], 4096, true).is_ok());
        assert!(check_download(*b"PK", 100, false).is_err());
        assert!(check_download(*b"<h", 4096, false).is_err());
        assert!(check_download(*b"PK", 4096, true).is_err());
    }

    #[test]
    fn cancel_token_is_shared_across_clones() {
        let token = CancelToken::new();
        let other = token.clone();
        assert!(!other.is_cancelled());
        token.cancel();
        assert!(other.is_cancelled());
    }

    #[test]
    fn transcript_keeps_only_the_end() {
        let mut t = Transcript::new(10);
        for i in 0..100 {
            t.push(&format!("line {i}"));
        }
        assert!(t.text.len() <= 20);
        assert!(t.text.ends_with("line 99\n"));
    }

    #[test]
    fn managed_paths_and_resolution() {
        let managed = managed_exe(Path::new("D:\\data"));
        assert!(managed.ends_with(exe_name()));
        assert!(managed.to_string_lossy().contains("tools"));
        assert_eq!(resolve_exe(None, &managed), managed);
        let missing = Path::new("D:\\nowhere\\steamcmd.exe");
        assert_eq!(resolve_exe(Some(missing), &managed), managed);
    }
}
