//! Starting, stopping and talking to one server (port of `services/serverControl.js` and the launch half of
//! `services/windowlessLauncher.js`).
//!
//! Every function takes the server's entry and does the work; holding the server's job lock (`ops`) is the caller's business,
//! as it is in Node where the routes do it.

use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gp_core::paths::DataDirs;
use gp_games::{Launch, Profile, Profiles, RconDialect};
use gp_platform::{SpawnSpec, IS_WINDOWS};
use gp_protocols::rcon::{Dialect, Rcon, RconConfig};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use crate::entry::ServerEntry;
use crate::intent::{Desired, IntentStore};
use crate::logs;
use crate::ops::Ops;
use crate::ownership::{classify, keep_port, Found};
use crate::pids::PidRegistry;
use crate::store::ServerStore;

/// A failure with the HTTP status the Node app gave it (409 refused, 503 could not check, 500 otherwise).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcError {
    pub status: u16,
    pub message: String,
}

impl ProcError {
    pub fn new(message: impl Into<String>) -> ProcError {
        ProcError {
            status: 500,
            message: message.into(),
        }
    }

    pub fn with_status(status: u16, message: impl Into<String>) -> ProcError {
        ProcError {
            status,
            message: message.into(),
        }
    }
}

impl fmt::Display for ProcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProcError {}

/// What a start or stop reports: `{ success, message }` as the control routes answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub success: bool,
    pub message: String,
}

fn ok(message: String) -> Outcome {
    Outcome {
        success: true,
        message,
    }
}

/// The waits the Node code hard-wires, in one place so tests can shorten them.
#[derive(Debug, Clone)]
pub struct Tuning {
    /// A program that dies within this long of starting was given bad arguments or lacks a file.
    pub early_exit_window: Duration,
    /// How often a stop looks to see whether the program has gone.
    pub poll: Duration,
    /// The pause after a save command, because the reply only acknowledges the command, not the write to disk.
    pub save_settle: Duration,
    /// Generous: a busy world can take a while to acknowledge a stop.
    pub rcon_stop_timeout: Duration,
    /// For an interactive RCON command.
    pub rcon_command_timeout: Duration,
    /// Telnet (7 Days to Die) save: how long to wait for the connection, and how long to let it save.
    pub telnet_timeout: Duration,
    pub telnet_settle: Duration,
    /// Replaces the profile's stop grace when set (tests).
    pub grace_override: Option<Duration>,
    /// A start script that has not failed by now is taken to have launched (some launchers stay in the foreground for good).
    pub script_window: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            early_exit_window: Duration::from_millis(3000),
            poll: Duration::from_millis(2000),
            save_settle: Duration::from_millis(5000),
            rcon_stop_timeout: Duration::from_millis(30_000),
            rcon_command_timeout: Duration::from_millis(8000),
            telnet_timeout: Duration::from_millis(8000),
            telnet_settle: Duration::from_millis(5000),
            grace_override: None,
            script_window: Duration::from_millis(5000),
        }
    }
}

/// What a start will actually do about the window (port of effectiveWindowMode): the server's own setting if it has one,
/// otherwise the panel's default. Windowless needs a launch definition (without one it quietly becomes hidden, which works for
/// every script); Minecraft only chooses between direct and script. Without window control (Linux) there is nothing to hide:
/// always the program itself, detached.
pub fn effective_window_mode(entry: &ServerEntry, default: &str) -> &'static str {
    if !IS_WINDOWS {
        return "windowless";
    }
    let known = |m: &str| match m {
        "minimized" => Some("minimized"),
        "hidden" => Some("hidden"),
        "windowless" => Some("windowless"),
        _ => None,
    };
    let requested = entry
        .window_mode
        .as_deref()
        .and_then(known)
        .or_else(|| known(default))
        .unwrap_or("hidden");
    if entry.kind == "minecraft" {
        return if requested == "windowless" && entry.launch.is_some() {
            "windowless"
        } else {
            "hidden"
        };
    }
    if requested == "windowless" && entry.launch.is_none() {
        return "hidden";
    }
    requested
}

/// Everything the process engine owns. Cheap to share: wrap it in an `Arc`.
pub struct Engine {
    pub servers: ServerStore,
    pub pids: PidRegistry,
    pub intent: IntentStore,
    pub ops: Ops,
    pub profiles: Arc<Profiles>,
    pub logs_dir: std::path::PathBuf,
    pub tuning: Tuning,
    /// Where the bundled launch scripts live (scripts/launch-hidden.ps1, scripts/launch-direct.ps1).
    pub resource_root: std::path::PathBuf,
    /// The panel's default window mode (servers.defaultWindowMode), asked each time a server starts.
    pub default_window_mode: Arc<dyn Fn() -> String + Send + Sync>,
}

impl Engine {
    /// The engine for a data directory: `servers.json`, `state/server-pids.json`, `state/server-intent.json` and
    /// `logs/servers/`, the same files the Node app uses.
    pub fn new(dirs: &DataDirs, profiles: Arc<Profiles>, ops: Ops) -> Engine {
        let data = &dirs.data_dir;
        Engine {
            servers: ServerStore::new(data.join("servers.json")),
            pids: PidRegistry::new(data.join("state").join("server-pids.json")),
            intent: IntentStore::new(data.join("state").join("server-intent.json")),
            ops,
            profiles,
            logs_dir: data.join("logs").join("servers"),
            tuning: Tuning::default(),
            resource_root: std::env::var_os("GHP_RESOURCE_ROOT").map_or_else(
                || std::path::PathBuf::from("resources"),
                std::path::PathBuf::from,
            ),
            default_window_mode: Arc::new(|| "hidden".to_string()),
        }
    }

    fn profile(&self, entry: &ServerEntry) -> &Profile {
        self.profiles.for_type(&entry.kind)
    }

    pub fn log_path(&self, entry: &ServerEntry) -> std::path::PathBuf {
        logs::server_log_path(&self.logs_dir, &entry.name)
    }

    // ---- start ---------------------------------------------------------------------------------------------------

    /// Start the server's program with no window. Resolves once it is running (or has clearly failed); the program is
    /// left running on its own after this returns.
    pub async fn start(&self, entry: &ServerEntry) -> Result<Outcome, ProcError> {
        // Recorded first: from here on the server is meant to be running, which is what tells a later crash apart from a
        // deliberate stop.
        self.intent.set(&entry.name, Desired::Running);
        let mode = effective_window_mode(entry, &(self.default_window_mode)());
        if mode == "windowless" {
            self.launch_windowless(entry).await?;
            return Ok(ok(format!(
                "{} is starting{}...",
                entry.name,
                if IS_WINDOWS { " (no window)" } else { "" }
            )));
        }
        self.launch_script(entry, mode).await?;
        Ok(ok(format!("{} is starting...", entry.name)))
    }

    /// Windows servers that keep a console window (hidden or minimised) start through PowerShell, which chooses the window
    /// style: a pack game runs its program directly, anything else runs its start script. Hiding and showing the window
    /// afterwards is the panel's window code, not here.
    async fn launch_script(&self, entry: &ServerEntry, mode: &str) -> Result<(), ProcError> {
        let scripts = self.resource_root.join("scripts");
        let launch = entry
            .launch
            .as_ref()
            .filter(|l| l.from_pack && !l.exe.is_empty());
        let mut argv: Vec<String> = [
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ]
        .map(String::from)
        .to_vec();
        let mut env = std::collections::BTreeMap::new();
        let mut cwd = entry.working_dir.clone().filter(|w| !w.is_empty());
        if let Some(l) = launch {
            if let Some(problem) = l.problem() {
                return Err(ProcError::new(problem));
            }
            l.write_script_files();
            argv.push(
                scripts
                    .join("launch-direct.ps1")
                    .to_string_lossy()
                    .into_owned(),
            );
            argv.extend(["-FilePath".to_string(), l.exe.clone()]);
            argv.extend([
                "-WindowStyle".to_string(),
                if mode == "minimized" {
                    "Minimized"
                } else {
                    "Hidden"
                }
                .to_string(),
            ]);
            if let Some(dir) = l.cwd.as_deref().filter(|d| !d.is_empty()) {
                argv.extend(["-WorkingDir".to_string(), dir.to_string()]);
            }
            if let Some(line) = l.args.as_deref().filter(|a| !a.is_empty()) {
                argv.extend(["-ArgLine".to_string(), line.to_string()]);
            }
            env = l.env.clone();
            cwd = l.cwd.clone().filter(|d| !d.is_empty()).or(cwd);
        } else {
            let Some(script) = entry.start_script_path.as_deref().filter(|s| !s.is_empty()) else {
                return Err(ProcError::new("The panel doesn't know how to start this server, because it has no start script. Add one in the server's settings."));
            };
            argv.push(
                scripts
                    .join("launch-hidden.ps1")
                    .to_string_lossy()
                    .into_owned(),
            );
            argv.extend(["-ScriptPath".to_string(), script.to_string()]);
            if !entry.skips_working_dir() {
                if let Some(dir) = &cwd {
                    argv.extend(["-WorkingDir".to_string(), dir.clone()]);
                }
            }
        }
        let cwd_path = cwd.map_or_else(
            || std::env::current_dir().unwrap_or_default(),
            std::path::PathBuf::from,
        );
        let log_path = self.log_path(entry);
        let log = logs::open_for_start(&log_path)
            .map_err(|e| ProcError::new(format!("Couldn't open the server's log: {e}")))?;
        let mut child = gp_platform::spawn_server(SpawnSpec {
            exe: "powershell.exe",
            args_line: None,
            argv: &argv,
            cwd: &cwd_path,
            env: &env,
            priority: None,
            log,
        })
        .map_err(|e| ProcError::new(format!("Failed to execute start script: {e}")))?;
        // A script that launches the game by detaching it exits almost at once; a non-zero code means the script itself
        // failed. A launcher that stays in the foreground never exits, which is fine: no error within the window = launched.
        let deadline = tokio::time::Instant::now() + self.tuning.script_window;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                if !status.success() {
                    let output = logs::tail_of(&log_path, 1500);
                    let reason = if output.trim().is_empty() {
                        format!("script exited with code {}", status.code().unwrap_or(-1))
                    } else {
                        output.trim().to_string()
                    };
                    return Err(ProcError::new(format!(
                        "Failed to execute start script: {reason}"
                    )));
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::task::spawn_blocking(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    /// What to run for this entry: its `launch`, or on Linux a start script run with the shell.
    fn launch_of(entry: &ServerEntry) -> Launch {
        if let Some(l) = &entry.launch {
            return l.clone();
        }
        match entry.start_script_path.as_deref().filter(|s| !s.is_empty()) {
            Some(script) if !IS_WINDOWS => Launch {
                exe: "/bin/sh".into(),
                argv: vec![script.to_string()],
                cwd: Some(
                    entry
                        .working_dir
                        .clone()
                        .filter(|w| !w.is_empty())
                        .or_else(|| {
                            Path::new(script)
                                .parent()
                                .map(|p| p.to_string_lossy().into_owned())
                        })
                        .unwrap_or_default(),
                ),
                ..Launch::default()
            },
            _ => Launch::default(),
        }
    }

    async fn launch_windowless(&self, entry: &ServerEntry) -> Result<u32, ProcError> {
        let launch = Self::launch_of(entry);
        if let Some(problem) = launch.problem() {
            return Err(ProcError::new(problem));
        }
        launch.write_script_files();

        let log_path = self.log_path(entry);
        let log = logs::open_for_start(&log_path)
            .map_err(|e| ProcError::new(format!("Couldn't open the server's log: {e}")))?;
        let cwd = launch.working_dir();
        let mut child = gp_platform::spawn_server(SpawnSpec {
            exe: &launch.exe,
            args_line: launch.args.as_deref(),
            argv: &launch.argv,
            cwd: &cwd,
            env: &launch.env,
            priority: launch.priority.as_deref(),
            log,
        })
        .map_err(|e| ProcError::new(format!("Failed to start {}: {e}", launch.exe)))?;
        let pid = child.id();
        let exe_name = Path::new(&launch.exe)
            .file_name()
            .map_or_else(|| launch.exe.clone(), |n| n.to_string_lossy().into_owned());

        // A program that dies straight away has almost always been given bad arguments or is missing a file: say so rather
        // than reporting a launch.
        let deadline = tokio::time::Instant::now() + self.tuning.early_exit_window;
        let mut exited = None;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                exited = Some(status);
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if let Some(status) = exited.filter(|s| !s.success()) {
            let code = status.code().unwrap_or(-1);
            let output = logs::tail_of(&log_path, 1500);
            let tail = if output.is_empty() {
                String::new()
            } else {
                format!(" Its output:\n{output}")
            };
            return Err(ProcError::new(format!(
                "{exe_name} exited straight away (code {code}).{tail}"
            )));
        }

        let start =
            tokio::task::spawn_blocking(move || gp_platform::process(pid).map(|p| p.start_time))
                .await
                .ok()
                .flatten();
        self.pids.record(&entry.name, pid, &exe_name, start);
        // Nothing waits on the child otherwise, and on Linux an unreaped child lingers as a zombie once it exits.
        tokio::task::spawn_blocking(move || {
            let _ = child.wait();
        });
        Ok(pid)
    }

    // ---- stop ----------------------------------------------------------------------------------------------------

    /// Stop a server: RCON when configured, otherwise a close request to its own program, forced after a grace period.
    pub async fn stop(&self, entry: &ServerEntry) -> Result<Outcome, ProcError> {
        self.intent.set(&entry.name, Desired::Stopped);
        let profile = self.profile(entry);
        let has_process_name = entry
            .process_name
            .as_deref()
            .is_some_and(|n| !n.trim().is_empty());

        if let (Some(_), Some(pw)) = (entry.rcon_port, entry.rcon_password.as_deref()) {
            if !pw.is_empty() {
                return match self.rcon_stop(entry, profile).await {
                    Ok(()) => {
                        self.pids.forget(&entry.name);
                        Ok(ok(format!("{} stop command sent via RCON.", entry.name)))
                    }
                    // RCON not answering does not have to mean Stop can't work: a hung server is exactly when someone
                    // reaches for Stop. Where the process can be identified, close it directly instead of giving up.
                    Err(rcon_error) if has_process_name => {
                        tracing::warn!(
                            "RCON stop failed for {} ({rcon_error}); closing the process directly.",
                            entry.name
                        );
                        let result = self.graceful_then_force_kill(entry).await?;
                        self.pids.forget(&entry.name);
                        Ok(ok(format!(
                            "RCON didn't answer, so the process was closed directly. {}",
                            result.message
                        )))
                    }
                    Err(rcon_error) => Err(ProcError::new(format!(
                        "RCON command failed: {rcon_error}. Is the server online?"
                    ))),
                };
            }
        }

        if has_process_name {
            // 7 Days to Die is the one non-RCON game with a real remote save command (telnet).
            if entry.telnet_port.is_some() {
                self.telnet_save(entry).await;
            }
            let result = self.graceful_then_force_kill(entry).await?;
            self.pids.forget(&entry.name);
            return Ok(result);
        }

        // A server the panel launched itself has a known process id, which is enough to stop it when nothing else
        // identifies it.
        if let Some(pid) = self.pids.live_pid(&entry.name) {
            let result = self.stop_by_pid(entry, pid).await;
            self.pids.forget(&entry.name);
            return Ok(result);
        }
        Err(ProcError::new(format!(
            "No stop method is configured for {}.",
            entry.name
        )))
    }

    async fn rcon_stop(&self, entry: &ServerEntry, profile: &Profile) -> io::Result<()> {
        let mut rcon = self
            .rcon_connect(entry, self.tuning.rcon_stop_timeout)
            .await?;
        if let Some(save) = &profile.save {
            match rcon.send(save).await {
                // The reply acknowledges the command, not that the write to disk has finished: give it a few seconds
                // before the stop that follows tears the process down.
                Ok(_) => tokio::time::sleep(self.tuning.save_settle).await,
                Err(e) => tracing::warn!("Save command failed for {} before stop: {e}", entry.name),
            }
        }
        // A stopping server often closes the connection without answering, so do not wait for a reply.
        rcon.send_no_reply(&profile.stop_command).await
    }

    async fn rcon_connect(&self, entry: &ServerEntry, timeout: Duration) -> io::Result<Rcon> {
        let (Some(port), Some(password)) = (entry.rcon_port, entry.rcon_password.clone()) else {
            return Err(io::Error::other("RCON is not configured"));
        };
        let dialect = match self.profile(entry).rcon_dialect {
            RconDialect::Sequential => Dialect::Sequential,
            _ => Dialect::Source,
        };
        Rcon::connect(&RconConfig {
            host: entry
                .host
                .clone()
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| "127.0.0.1".into()),
            port,
            password,
            dialect,
            timeout,
        })
        .await
    }

    /// Send an arbitrary RCON command and return the raw reply. Some games (ARK in particular) only accept one RCON session at
    /// a time and the poller connects periodically too, so a command at the wrong moment can wait for the session to free up;
    /// the timeout keeps that a clear error instead of a hung request.
    pub async fn send_rcon_command(
        &self,
        entry: &ServerEntry,
        command: &str,
    ) -> Result<String, ProcError> {
        if entry.rcon_port.is_none() || entry.rcon_password.as_deref().unwrap_or("").is_empty() {
            return Err(ProcError::new(format!(
                "RCON is not configured for {}.",
                entry.name
            )));
        }
        let run = async {
            let mut rcon = self
                .rcon_connect(entry, self.tuning.rcon_command_timeout)
                .await?;
            // Some commands never get an answer; waiting for one would only time out.
            if self.profile(entry).answers_nothing(command) {
                rcon.send_no_reply(command).await?;
                Ok::<String, io::Error>(String::new())
            } else {
                rcon.send(command).await
            }
        };
        run.await.map_err(|e| {
            ProcError::new(format!(
                "RCON command failed: {e}. The server may be busy (only one RCON session at a time) — try again in a few seconds."
            ))
        })
    }

    /// 7 Days to Die: save over the plain-text console. A game that wants another command says so in the entry; one with a
    /// line break in it would send a second command, so it is ignored. Never fails: the stop goes ahead either way.
    async fn telnet_save(&self, entry: &ServerEntry) {
        let wanted = entry
            .telnet_save_command
            .as_deref()
            .map(str::trim)
            .unwrap_or("");
        let command = if !wanted.is_empty() && !wanted.contains(['\r', '\n', '\0']) {
            wanted
        } else {
            "saveworld"
        };
        let Some(port) = entry.telnet_port else {
            return;
        };
        let host = entry
            .host
            .clone()
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "127.0.0.1".into());
        let run = async {
            let mut socket = TcpStream::connect((host.as_str(), port)).await?;
            socket.write_all(format!("{command}\n").as_bytes()).await?;
            // No reliable "save finished" signal over telnet: the same grace window as the RCON save commands.
            tokio::time::sleep(self.tuning.telnet_settle).await;
            io::Result::Ok(())
        };
        match tokio::time::timeout(self.tuning.telnet_timeout + self.tuning.telnet_settle, run)
            .await
        {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!("Telnet save failed for {}: {e}", entry.name),
            Err(_) => tracing::warn!("Telnet save timed out for {}", entry.name),
        }
    }

    fn grace(&self, entry: &ServerEntry) -> Duration {
        self.tuning
            .grace_override
            .unwrap_or(self.profile(entry).stop_grace)
    }

    /// The server's own running programs and any others that merely share the name.
    pub async fn find_processes(&self, entry: &ServerEntry) -> Found {
        let Some(name) = entry.process_name.clone().filter(|n| !n.trim().is_empty()) else {
            return Found::default();
        };
        let roots: Vec<String> = entry
            .roots()
            .iter()
            .map(|r| r.to_string_lossy().into_owned())
            .collect();
        let found = tokio::task::spawn_blocking(move || {
            // A listing that failed is "unknown", not "nothing is running": see `Found::owned_running`.
            gp_platform::try_find_by_name(name.trim()).map_or_else(
                || Found {
                    unknown: true,
                    ..Found::default()
                },
                |all| classify(&roots, all),
            )
        })
        .await
        .unwrap_or_else(|_| Found {
            unknown: true,
            ..Found::default()
        });
        keep_port(found, entry)
    }

    async fn terminate(pid: u32, force: bool) {
        let _ = tokio::task::spawn_blocking(move || gp_platform::terminate(pid, force)).await;
    }

    /// Ask the server's own programs to close, then force them after the grace period. Only programs running from inside this
    /// server's folder are ever closed: stopping by image name used to close every program with that name on the PC, so
    /// stopping one Valheim server stopped all of them.
    async fn graceful_then_force_kill(&self, entry: &ServerEntry) -> Result<Outcome, ProcError> {
        let grace = self.grace(entry);
        let found = self.find_processes(entry).await;
        if found.owned.is_empty() {
            if let Some(pid) = self.pids.live_pid(&entry.name) {
                return Ok(self.stop_by_pid_with(entry, pid, grace).await);
            }
            if found.unknown {
                // Not "it wasn't running": the lookup failed, and nothing is known about what is.
                return Err(ProcError::with_status(503, "Couldn't check what is running just now (the PC may be very busy), so nothing was stopped. Try again in a moment."));
            }
            if !found.foreign.is_empty() {
                return Err(ProcError::with_status(
                    409,
                    format!(
                        "{} is running, but not from {}'s folder, so it is another server's and was left alone. Nothing was stopped.",
                        entry.process_name.as_deref().unwrap_or(""),
                        entry.name
                    ),
                ));
            }
            return Ok(ok(format!("{} wasn't running.", entry.name)));
        }

        for p in &found.owned {
            Self::terminate(p.pid, false).await;
        }
        let deadline = tokio::time::Instant::now() + grace;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(self.tuning.poll).await;
            if self.find_processes(entry).await.owned_gone() {
                return Ok(ok(format!("{} closed gracefully.", entry.name)));
            }
        }

        let last = self.find_processes(entry).await;
        if last.unknown {
            return Err(ProcError::with_status(503, format!("{} was asked to close, but the PC is too busy to check whether it did. Look at its status and press Stop again if it is still running.", entry.name)));
        }
        for p in &last.owned {
            Self::terminate(p.pid, true).await;
        }
        Ok(ok(format!(
            "{} didn't close on its own within {}s — force-stopped.",
            entry.name,
            grace.as_secs()
        )))
    }

    async fn stop_by_pid(&self, entry: &ServerEntry, pid: u32) -> Outcome {
        self.stop_by_pid_with(entry, pid, self.grace(entry)).await
    }

    /// Close request first, then a forced kill of the whole tree if it is still running after the grace period. By process
    /// id, so it can only ever affect the program the panel started.
    async fn stop_by_pid_with(&self, entry: &ServerEntry, pid: u32, grace: Duration) -> Outcome {
        Self::terminate(pid, false).await;
        let deadline = tokio::time::Instant::now() + grace;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(self.tuning.poll).await;
            if self.pids.live_pid(&entry.name).is_none() {
                return ok(format!("{} closed gracefully.", entry.name));
            }
        }
        Self::terminate(pid, true).await;
        ok(format!(
            "{} didn't close on its own within {}s — force-stopped.",
            entry.name,
            grace.as_secs()
        ))
    }
}
