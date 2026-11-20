//! cloudflared on this PC (Node's `services/cloudflared.js`): finding or downloading the program, reading an existing tunnel's
//! settings, and running it as a child of the panel. A run that dies is restarted with a back-off, and stopping it stops it for
//! good.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gp_net::{Client, DownloadOpts};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Cloudflare's release page, pinned in code (a settable address would let someone run another program).
const RELEASE_API: &str = "https://api.github.com/repos/cloudflare/cloudflared/releases/latest";
const HOSTS: [&str; 3] = [
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
];
const MAX_LINES: usize = 80;
/// The smallest a real cloudflared is; an error page or a captive portal is far smaller.
const MIN_PROGRAM_BYTES: u64 = 5_000_000;

/// Where cloudflared is, and whether it is the panel's own copy, one found on the PC, or a test stand-in.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub exe: PathBuf,
    pub source: &'static str,
    pub pre: Vec<String>,
}

#[cfg(windows)]
const ASSET: &str = "cloudflared-windows-amd64.exe";
#[cfg(not(windows))]
const ASSET: &str = "cloudflared-linux-amd64";
#[cfg(windows)]
const EXE_NAME: &str = "cloudflared.exe";
#[cfg(not(windows))]
const EXE_NAME: &str = "cloudflared";
#[cfg(windows)]
const MAGIC: [u8; 2] = [0x4d, 0x5a];
#[cfg(not(windows))]
const MAGIC: [u8; 2] = [0x7f, 0x45];

fn home_dir() -> Option<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The folder the panel's own copy lives in.
pub fn tools_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("tools").join("cloudflared")
}

/// The panel's own copy's path.
pub fn managed_exe(data_dir: &Path) -> PathBuf {
    tools_dir(data_dir).join(EXE_NAME)
}

fn system_candidates() -> Vec<PathBuf> {
    if cfg!(windows) {
        let pf86 =
            std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| "C:\\Program Files (x86)".into());
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into());
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        vec![
            PathBuf::from(pf86).join("cloudflared").join(EXE_NAME),
            PathBuf::from(pf).join("cloudflared").join(EXE_NAME),
            PathBuf::from(local)
                .join("Microsoft")
                .join("WinGet")
                .join("Links")
                .join(EXE_NAME),
        ]
    } else {
        let mut out = vec![
            PathBuf::from("/usr/local/bin/cloudflared"),
            PathBuf::from("/usr/bin/cloudflared"),
        ];
        if let Some(home) = home_dir() {
            out.push(home.join(".local").join("bin").join("cloudflared"));
        }
        out
    }
}

/// The program to run: a test stand-in (`GHP_CLOUDFLARED_EXE`, with `GHP_CLOUDFLARED_PREARGS` as a JSON list), the panel's copy,
/// or one on the PC. `GHP_CLOUDFLARED_NONE` makes it look absent, for tests.
pub fn find(data_dir: &Path) -> Option<Found> {
    if std::env::var_os("GHP_CLOUDFLARED_NONE").is_some() {
        return None;
    }
    if let Some(exe) = std::env::var_os("GHP_CLOUDFLARED_EXE").filter(|v| !v.is_empty()) {
        let pre = std::env::var("GHP_CLOUDFLARED_PREARGS")
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default();
        return Some(Found {
            exe: PathBuf::from(exe),
            source: "stand-in",
            pre,
        });
    }
    let managed = managed_exe(data_dir);
    if managed.exists() {
        return Some(Found {
            exe: managed,
            source: "panel",
            pre: Vec::new(),
        });
    }
    system_candidates()
        .into_iter()
        .find(|p| p.exists())
        .map(|exe| Found {
            exe,
            source: "system",
            pre: Vec::new(),
        })
}

/// A tunnel set up on this PC by hand (`cloudflared tunnel create`).
#[derive(Debug, Clone, PartialEq)]
pub struct Detected {
    pub tunnel: String,
    pub credentials_file: String,
    pub hostnames: Vec<String>,
    pub credentials_found: bool,
    pub config_file: String,
}

/// Node's `parseTunnelConfig`: the few fields the panel needs, read line by line (not a YAML parser).
pub fn parse_tunnel_config(text: &str) -> (Option<String>, Option<String>, Vec<String>) {
    let mut tunnel = None;
    let mut creds = None;
    let mut hostnames = Vec::new();
    for raw in text.lines() {
        let line = strip_comment(raw);
        let trimmed = line.trim_start();
        if let Some(rest) = line.strip_prefix("tunnel:") {
            if !line.starts_with(char::is_whitespace) {
                tunnel = first_word(rest).map(unquote);
                continue;
            }
        }
        if let Some(rest) = line.strip_prefix("credentials-file:") {
            if !line.starts_with(char::is_whitespace) {
                let value = rest.trim();
                if !value.is_empty() {
                    creds = Some(unquote(value));
                }
                continue;
            }
        }
        if let Some(rest) = trimmed.strip_prefix('-') {
            if let Some(value) = rest.trim_start().strip_prefix("hostname:") {
                if let Some(name) = first_word(value) {
                    hostnames.push(unquote(name));
                }
            }
        }
    }
    (tunnel, creds, hostnames)
}

/// The text before a ` #` comment, as Node's `\s+#.*$` removes it.
fn strip_comment(line: &str) -> String {
    let bytes = line.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'#' && i > 0 && bytes[i - 1].is_ascii_whitespace() {
            return line[..i].trim_end().to_string();
        }
    }
    line.to_string()
}

fn first_word(text: &str) -> Option<&str> {
    text.split_whitespace().next()
}

fn unquote(text: &str) -> String {
    text.trim_matches(|c| c == '"' || c == '\'').to_string()
}

/// The tunnel of `~/.cloudflared/config.yml`, if the PC has one with credentials named.
pub fn existing_tunnel() -> Option<Detected> {
    let dir = home_dir()?.join(".cloudflared");
    let file = dir.join("config.yml");
    let text = std::fs::read_to_string(&file).ok()?;
    let (tunnel, creds, hostnames) = parse_tunnel_config(&text);
    let (tunnel, creds) = (tunnel?, creds?);
    let path = Path::new(&creds);
    let credentials = if path.is_absolute() {
        path.to_path_buf()
    } else {
        dir.join(path)
    };
    Some(Detected {
        tunnel,
        credentials_found: credentials.exists(),
        credentials_file: credentials.to_string_lossy().into_owned(),
        hostnames,
        config_file: file.to_string_lossy().into_owned(),
    })
}

/// What one line of cloudflared's output says (Node's `readTunnelLine`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineRead {
    pub url: Option<String>,
    pub registered: bool,
    pub failed: bool,
}

pub fn read_tunnel_line(line: &str) -> LineRead {
    let lower = line.to_ascii_lowercase();
    LineRead {
        url: quick_url(&lower),
        registered: lower.contains("registered tunnel connection"),
        failed: refused(&lower),
    }
}

/// The first `https://<name>.trycloudflare.com` in a lower-cased line.
fn quick_url(lower: &str) -> Option<String> {
    const SUFFIX: &str = ".trycloudflare.com";
    let mut from = 0;
    while let Some(at) = lower[from..].find("https://") {
        let start = from + at;
        let name_start = start + "https://".len();
        let name_len = lower[name_start..]
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
            .count();
        let name_end = name_start + name_len;
        if name_len > 0 && lower[name_end..].starts_with(SUFFIX) {
            return Some(lower[start..name_end + SUFFIX.len()].to_string());
        }
        from = name_start;
    }
    None
}

/// Node's refusal pattern: `failed to` or `error` followed later by a word about credentials, or the two fixed messages.
fn refused(lower: &str) -> bool {
    if lower.contains("invalid tunnel secret") || lower.contains("failed to unmarshal") {
        return true;
    }
    let words = ["authenticat", "unauthori", "token", "credential"];
    ["failed to", "error"].iter().any(|prefix| {
        lower.match_indices(prefix).any(|(at, _)| {
            let rest = &lower[at + prefix.len()..];
            words.iter().any(|w| rest.contains(w))
        })
    })
}

/// The run's state, as the status shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Live {
    pub status: String,
    pub url: Option<String>,
    pub connections: u64,
    pub error: Option<String>,
    pub started_at: Option<i64>,
    pub pid: Option<u32>,
    pub lines: VecDeque<String>,
    pub restarts: u64,
}

impl Default for Live {
    fn default() -> Self {
        Live {
            status: "stopped".into(),
            url: None,
            connections: 0,
            error: None,
            started_at: None,
            pid: None,
            lines: VecDeque::new(),
            restarts: 0,
        }
    }
}

/// What to run: the program, its arguments and the token to put in the environment (never on the command line).
#[derive(Debug, Clone)]
pub struct Spec {
    pub found: Found,
    pub args: Vec<String>,
    pub token: Option<String>,
    /// Where the running child's pid is written, so a panel that dies without stopping it can stop it next time.
    pub pid_file: PathBuf,
}

/// The pid file's content: the child's pid and the program it was started from.
fn write_pid(pid_file: &Path, pid: u32, exe: &Path) {
    if let Some(dir) = pid_file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text = json!({ "pid": pid, "exe": exe.to_string_lossy() }).to_string();
    let _ = std::fs::write(pid_file, text);
}

/// Node's `stopStale`: if the panel was killed without a chance to stop its tunnel, stops the one it left behind, and only that
/// one (the same pid, still running the same program). The file is removed either way.
fn stop_stale(pid_file: &Path) {
    let saved = std::fs::read_to_string(pid_file)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    if let Some(pid) = saved
        .as_ref()
        .and_then(|s| s.get("pid"))
        .and_then(Value::as_u64)
        .filter(|p| *p > 0)
        .and_then(|p| u32::try_from(p).ok())
    {
        let saved_exe = saved
            .as_ref()
            .and_then(|s| s.get("exe"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        let running = gp_platform::try_find_by_name(EXE_NAME).unwrap_or_default();
        let same = running
            .iter()
            .find(|p| p.pid == pid)
            .and_then(|p| p.exe.as_ref())
            .map(|exe| exe.to_string_lossy().to_lowercase());
        if !saved_exe.is_empty() && same.as_deref() == Some(saved_exe.as_str()) {
            let _ = gp_platform::terminate(pid, true);
        }
    }
    let _ = std::fs::remove_file(pid_file);
}

/// The tunnel runner: one supervised child at a time.
#[derive(Default)]
pub struct Tunnel {
    live: Mutex<Live>,
    run: tokio::sync::Mutex<Option<Run>>,
}

struct Run {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
    pid_file: PathBuf,
}

impl Tunnel {
    /// The status object (Node's `tunnelState`).
    pub fn snapshot(&self) -> Value {
        let live = lock(&self.live);
        let lines: Vec<&String> = live
            .lines
            .iter()
            .skip(live.lines.len().saturating_sub(30))
            .collect();
        json!({
            "status": live.status,
            "url": live.url,
            "connections": live.connections,
            "error": live.error,
            "startedAt": live.started_at,
            "pid": live.pid,
            "lines": lines,
            "restarts": live.restarts,
        })
    }

    pub fn url(&self) -> Option<String> {
        lock(&self.live).url.clone()
    }

    /// Starts the run in the background. A run already going is stopped first.
    pub async fn start(self: &Arc<Self>, spec: Spec) {
        self.stop().await;
        let pid_file = spec.pid_file.clone();
        let _ = tokio::task::spawn_blocking(move || stop_stale(&pid_file)).await;
        lock(&self.live).restarts = 0;
        let (tx, rx) = oneshot::channel();
        let me = self.clone();
        let pid_file = spec.pid_file.clone();
        let task = tokio::spawn(async move { supervise(me, spec, rx).await });
        *self.run.lock().await = Some(Run {
            stop: tx,
            task,
            pid_file,
        });
    }

    /// Stops the child and does not bring it back.
    pub async fn stop(&self) {
        let run = self.run.lock().await.take();
        if let Some(run) = run {
            let _ = run.stop.send(());
            let _ = tokio::time::timeout(Duration::from_secs(5), run.task).await;
            let _ = std::fs::remove_file(&run.pid_file);
        }
        mark_stopped(&self.live);
    }

    fn on_line(&self, line: &str) {
        let text = line.trim_end();
        if text.trim().is_empty() {
            return;
        }
        let read = read_tunnel_line(text);
        let mut live = lock(&self.live);
        live.lines.push_back(text.to_string());
        while live.lines.len() > MAX_LINES {
            live.lines.pop_front();
        }
        if let Some(url) = read.url {
            live.url = Some(url);
        }
        if read.registered {
            live.connections += 1;
            live.status = "connected".into();
            live.error = None;
        }
        if read.failed {
            live.error =
                Some("Cloudflare refused the tunnel's credentials. Check the token.".into());
        }
    }
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}

fn mark_stopped(live: &Mutex<Live>) {
    let mut live = lock(live);
    live.status = "stopped".into();
    live.url = None;
    live.connections = 0;
    live.pid = None;
}

/// Runs the child, reads its output, and restarts it after a failure with a back-off (5 s, 10 s ... 5 min). Ends when told to stop.
async fn supervise(me: Arc<Tunnel>, spec: Spec, mut stop: oneshot::Receiver<()>) {
    loop {
        {
            let mut live = lock(&me.live);
            live.status = "starting".into();
            live.url = None;
            live.connections = 0;
            live.error = None;
            live.lines.clear();
            live.started_at = Some(crate::identity::now_ms());
        }
        let mut cmd = tokio::process::Command::new(&spec.found.exe);
        cmd.args(&spec.found.pre)
            .args(&spec.args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        cmd.env_remove("TUNNEL_TOKEN");
        if let Some(token) = &spec.token {
            cmd.env("TUNNEL_TOKEN", token);
        }
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                let mut live = lock(&me.live);
                live.status = "error".into();
                live.error = Some(format!("Couldn't run cloudflared: {err}"));
                return;
            }
        };
        lock(&me.live).pid = child.id();
        if let Some(pid) = child.id() {
            write_pid(&spec.pid_file, pid, &spec.found.exe);
        }
        if let Some(out) = child.stdout.take() {
            tokio::spawn(read_output(me.clone(), out));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(read_output(me.clone(), err));
        }
        let exit = tokio::select! {
            status = child.wait() => Some(status),
            _ = &mut stop => None,
        };
        let Some(status) = exit else {
            let _ = child.kill().await;
            mark_stopped(&me.live);
            let _ = std::fs::remove_file(&spec.pid_file);
            return;
        };
        let _ = std::fs::remove_file(&spec.pid_file);
        let code = status.ok().and_then(|s| s.code());
        {
            let mut live = lock(&me.live);
            live.pid = None;
            live.status = "error".into();
            live.url = None;
            live.connections = 0;
            live.error.get_or_insert_with(|| match code {
                Some(c) => format!("cloudflared stopped (exit {c})."),
                None => "cloudflared stopped.".to_string(),
            });
            live.restarts += 1;
        }
        let restarts = lock(&me.live).restarts;
        let wait =
            Duration::from_secs(300u64.min(5 * 2u64.pow(restarts.saturating_sub(1).min(6) as u32)));
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = &mut stop => {
                mark_stopped(&me.live);
                return;
            }
        }
    }
}

async fn read_output<R: AsyncRead + Unpin>(me: Arc<Tunnel>, reader: R) {
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        me.on_line(&line);
    }
}

/// Downloads cloudflared from its GitHub release into the panel's tools folder, checks it, and runs `--version` on it before it
/// is trusted (Node's `installCloudflared`). `log` receives the progress lines the interface shows.
pub async fn install(
    data_dir: &Path,
    log: &(dyn Fn(String) + Send + Sync),
) -> Result<PathBuf, String> {
    let client = Client::builder()
        .user_agent("GodlyPanel")
        .api_timeout(Duration::from_secs(20))
        .download_timeout(Duration::from_secs(5 * 60))
        .allow_hosts(HOSTS)
        .build();
    log("Asking GitHub for the latest cloudflared release...".into());
    let release: Value = client
        .get_json(RELEASE_API, &[("Accept", "application/vnd.github+json")])
        .await
        .map_err(|e| format!("Couldn't ask GitHub for the latest cloudflared: {e}"))?;
    let tag = release
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let asset = release
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|list| {
            list.iter()
                .find(|a| a.get("name").and_then(Value::as_str) == Some(ASSET))
        })
        .ok_or_else(|| format!("The latest release ({tag}) has no {ASSET}."))?;
    let url = asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("The latest release ({tag}) has no {ASSET}."))?;
    if !url.starts_with("https://github.com/")
        && !url.starts_with("https://objects.githubusercontent.com/")
    {
        return Err("The download address isn't on GitHub, so it was not used.".into());
    }
    let size = asset.get("size").and_then(Value::as_u64).unwrap_or(0);
    log(format!(
        "Downloading cloudflared {tag} ({} MB)...",
        size / 1_048_576
    ));
    let expected = asset
        .get("digest")
        .and_then(Value::as_str)
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(str::to_string);
    let managed = managed_exe(data_dir);
    let dir = tools_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let part = dir.join(format!("{EXE_NAME}.download"));
    let opts = DownloadOpts {
        max_bytes: Some(300 * 1024 * 1024),
        sha256: expected.clone(),
        ..DownloadOpts::default()
    };
    if let Err(err) = client.download_to_file(url, &part, opts).await {
        let _ = std::fs::remove_file(&part);
        return Err(format!("Download failed: {err}"));
    }
    let head = read_head(&part);
    if head.len() < 2
        || head[..2] != MAGIC
        || std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0) < MIN_PROGRAM_BYTES
    {
        let _ = std::fs::remove_file(&part);
        return Err(format!("The download isn't {}.", kind()));
    }
    match expected {
        Some(_) => log("Checksum matches what GitHub published.".into()),
        None => log(format!(
            "GitHub didn't publish a checksum for this file; checked only that it is {}.",
            kind()
        )),
    }
    let runs = tokio::time::timeout(
        Duration::from_secs(20),
        tokio::process::Command::new(&part)
            .arg("--version")
            .output(),
    )
    .await;
    match runs {
        Ok(Ok(out)) if out.status.success() => {}
        Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {
            let _ = std::fs::remove_file(&part);
            return Err("It was downloaded but won't run.".into());
        }
    }
    std::fs::rename(&part, &managed).map_err(|e| e.to_string())?;
    log("cloudflared is ready.".into());
    Ok(managed)
}

fn kind() -> &'static str {
    if cfg!(windows) {
        "a Windows program"
    } else {
        "a Linux program"
    }
}

fn read_head(path: &Path) -> Vec<u8> {
    use std::io::Read;
    let mut buf = [0u8; 2];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut buf).map(|_| buf.to_vec()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn the_tunnel_config_is_read_line_by_line() {
        let text = "tunnel: abc-123 # the tunnel\ncredentials-file: \"C:/c/abc.json\"\ningress:\n  - hostname: panel.example.com\n    service: http://127.0.0.1:8080\n  - service: http_status:404\n";
        let (tunnel, creds, hosts) = parse_tunnel_config(text);
        assert_eq!(tunnel.as_deref(), Some("abc-123"));
        assert_eq!(creds.as_deref(), Some("C:/c/abc.json"));
        assert_eq!(hosts, vec!["panel.example.com".to_string()]);
    }

    #[test]
    fn a_tunnel_line_says_its_url_registration_and_refusal() {
        let url = read_tunnel_line("INF |  https://Quiet-Fox-1.trycloudflare.com  |");
        assert_eq!(
            url.url.as_deref(),
            Some("https://quiet-fox-1.trycloudflare.com")
        );
        assert!(read_tunnel_line("Registered tunnel connection connIndex=0").registered);
        assert!(read_tunnel_line("ERR failed to authenticate the tunnel").failed);
        assert!(read_tunnel_line("Invalid tunnel secret").failed);
        assert!(!read_tunnel_line("INF starting metrics server").failed);
    }
}
