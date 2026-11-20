//! The supervisor (ADR-016 item 2): runs one child process with the policy `electron/main/apiSupervisor.cjs`
//! had, writes its output to the log files, and stops it the way the shell does.
//!
//! The policy is a pure state machine ([`Policy`]). The actor ([`Supervisor::run`]) owns one child through
//! the [`Spawner`] and [`ChildProcess`] traits, so the tests use a fake child and a paused clock; the real
//! child is [`ProcessSpawner`].

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::future::{pending, Future};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{sleep_until, timeout_at, Instant};

use crate::channel::{self, FromNode, Line, ToNode};

/// Restart delays, one per crash in a row. The last one repeats.
pub const BACKOFF: [Duration; 6] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(16),
    Duration::from_secs(30),
];
/// Crashes inside this window count together.
pub const CRASH_WINDOW: Duration = Duration::from_secs(60);
/// This many crashes inside the window means `crashed`.
pub const MAX_CRASHES: usize = 5;
/// A run longer than this resets the count and the backoff.
pub const STABLE_UPTIME: Duration = Duration::from_secs(60);
/// How long a stop waits for the shutdown request before escalating.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(8);
/// How long each escalation step gets to take effect.
pub const KILL_GRACE: Duration = Duration::from_secs(2);
/// How long the output readers may keep draining after the child has exited.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

pub const LOG_TAIL_LINES: usize = 200;
pub const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;
pub const LOG_GENERATIONS: u32 = 3;

/// What to run. Built by [`crate::stack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub label: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Added to the inherited environment.
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    /// File name under `<data>/logs`.
    pub log_name: String,
    /// True when the child sends a `ready` message; false when running counts as ready.
    pub announces_ready: bool,
}

/// The state the supervisor reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Stopped,
    Starting,
    Ready,
    Restarting,
    Crashed,
}

impl State {
    pub fn as_str(&self) -> &'static str {
        match self {
            State::Stopped => "stopped",
            State::Starting => "starting",
            State::Ready => "ready",
            State::Restarting => "restarting",
            State::Crashed => "crashed",
        }
    }
}

/// What the policy says after a child exits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Restart { delay: Duration },
    Crashed { reason: String, count: usize },
}

/// The restart policy (`apiSupervisor.cjs`: backoff, crash window, stable-uptime reset).
#[derive(Debug, Default)]
pub struct Policy {
    backoff_index: usize,
    crash_times: Vec<Instant>,
}

impl Policy {
    pub fn new() -> Policy {
        Policy::default()
    }

    /// The child reported ready: the next crash starts the backoff again from the first delay.
    pub fn on_ready(&mut self) {
        self.backoff_index = 0;
    }

    /// Forget the crashes and the backoff (an explicit restart).
    pub fn reset(&mut self) {
        self.backoff_index = 0;
        self.crash_times.clear();
    }

    /// The child exited at `now`, having started at `started_at`.
    pub fn decide(&mut self, label: &str, started_at: Instant, now: Instant) -> Decision {
        if now.saturating_duration_since(started_at) > STABLE_UPTIME {
            self.reset();
        }
        self.crash_times
            .retain(|t| now.saturating_duration_since(*t) < CRASH_WINDOW);
        self.crash_times.push(now);
        let count = self.crash_times.len();
        if count >= MAX_CRASHES {
            return Decision::Crashed {
                reason: format!("{label} crashed {count} times in under a minute."),
                count,
            };
        }
        let index = self.backoff_index.min(BACKOFF.len() - 1);
        self.backoff_index += 1;
        Decision::Restart {
            delay: BACKOFF[index],
        }
    }
}

/// Something the child did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChildEvent {
    /// One line of stdout or stderr, without its line ending.
    Line(String),
    /// The child has exited. `code` is `None` when it was killed by a signal or has no code.
    Exited { code: Option<i32> },
}

/// One running child, as the supervisor sees it.
pub trait ChildProcess: Send + 'static {
    fn pid(&self) -> Option<u32>;
    /// Write `text` to the child's stdin as it is (the caller adds the newline).
    fn write_stdin(&mut self, text: &str) -> io::Result<()>;
    /// The next line of output or the exit. Must be cancel-safe.
    fn next_event(&mut self) -> impl Future<Output = ChildEvent> + Send;
    /// Ask the child to stop by signal. Returns `true` if a signal was sent (Linux: SIGTERM).
    fn terminate(&mut self) -> bool;
    /// Force the child and its tree to stop.
    fn kill_tree(&mut self);
}

/// Starts children.
pub trait Spawner: Send + Sync + 'static {
    type Child: ChildProcess;
    fn spawn(&self, spec: &Spec) -> io::Result<Self::Child>;
}

/// Rotation limits (the defaults are [`MAX_LOG_BYTES`], [`LOG_GENERATIONS`] and [`LOG_TAIL_LINES`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogLimits {
    pub max_bytes: u64,
    pub generations: u32,
    pub tail_lines: usize,
}

impl Default for LogLimits {
    fn default() -> Self {
        LogLimits {
            max_bytes: MAX_LOG_BYTES,
            generations: LOG_GENERATIONS,
            tail_lines: LOG_TAIL_LINES,
        }
    }
}

/// A log file that rotates (`api.log`, `api.log.1`, ...) and keeps the last lines in memory.
pub struct LogSink {
    path: PathBuf,
    file: Option<File>,
    bytes: u64,
    limits: LogLimits,
    tail: VecDeque<String>,
}

impl LogSink {
    pub fn open(dir: &Path, name: &str) -> io::Result<LogSink> {
        LogSink::open_with(dir, name, LogLimits::default())
    }

    pub fn open_with(dir: &Path, name: &str, limits: LogLimits) -> io::Result<LogSink> {
        fs::create_dir_all(dir)?;
        let path = dir.join(name);
        if file_len(&path) >= limits.max_bytes {
            rotate(&path, limits.generations);
        }
        let mut sink = LogSink {
            path,
            file: None,
            bytes: 0,
            limits,
            tail: VecDeque::new(),
        };
        sink.reopen()?;
        Ok(sink)
    }

    fn reopen(&mut self) -> io::Result<()> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        self.bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
        self.file = Some(file);
        Ok(())
    }

    /// Append one line. Log housekeeping never stops the child, so write errors are dropped.
    pub fn write_line(&mut self, text: &str) {
        if let Some(file) = self.file.as_mut() {
            let _ = writeln!(file, "{text}");
        }
        self.bytes += text.len() as u64 + 1;
        if self.bytes >= self.limits.max_bytes {
            self.file = None;
            rotate(&self.path, self.limits.generations);
            let _ = self.reopen();
        }
        self.tail.push_back(format!("{text}\n"));
        while self.tail.len() > self.limits.tail_lines {
            self.tail.pop_front();
        }
    }

    /// The kept lines, oldest first, each with its newline.
    pub fn tail_text(&self) -> String {
        self.tail.iter().map(String::as_str).collect()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// `name` -> `name.1` -> ... -> `name.<generations>`; the oldest is dropped. Missing files are skipped.
fn rotate(path: &Path, generations: u32) {
    let numbered = |n: u32| PathBuf::from(format!("{}.{n}", path.display()));
    let _ = fs::remove_file(numbered(generations));
    for n in (1..generations).rev() {
        let _ = fs::rename(numbered(n), numbered(n + 1));
    }
    let _ = fs::rename(path, numbered(1));
}

enum Command {
    Restart {
        reply: oneshot::Sender<()>,
    },
    Stop {
        timeout: Duration,
        reply: oneshot::Sender<()>,
    },
    ActiveJobs {
        timeout: Duration,
        reply: oneshot::Sender<Vec<Value>>,
    },
    LogTail {
        reply: oneshot::Sender<String>,
    },
    Send {
        message: ToNode,
    },
}

/// What the owner of a supervisor can ask it to do. Cheap to clone.
#[derive(Clone)]
pub struct SupervisorHandle {
    commands: mpsc::Sender<Command>,
    state: watch::Receiver<State>,
}

impl SupervisorHandle {
    pub fn state(&self) -> State {
        *self.state.borrow()
    }

    /// A receiver that wakes on every state change.
    pub fn subscribe(&self) -> watch::Receiver<State> {
        self.state.clone()
    }

    /// Stop the child (if any) and start it again with a fresh policy.
    pub async fn restart(&self) {
        let (reply, answer) = oneshot::channel();
        if self.commands.send(Command::Restart { reply }).await.is_ok() {
            let _ = answer.await;
        }
    }

    /// Ask the child to shut down; escalate after `timeout`. Returns once the child is down.
    pub async fn stop(&self, timeout: Duration) {
        let (reply, answer) = oneshot::channel();
        if self
            .commands
            .send(Command::Stop { timeout, reply })
            .await
            .is_ok()
        {
            let _ = answer.await;
        }
    }

    /// The jobs the child reports as running. Empty when the child is not ready, or does not answer in time.
    pub async fn active_jobs(&self, timeout: Duration) -> Vec<Value> {
        let (reply, answer) = oneshot::channel();
        if self
            .commands
            .send(Command::ActiveJobs { timeout, reply })
            .await
            .is_err()
        {
            return Vec::new();
        }
        answer.await.unwrap_or_default()
    }

    /// Write one message to the child's stdin (a no-op while there is no child).
    pub async fn send(&self, message: ToNode) {
        let _ = self.commands.send(Command::Send { message }).await;
    }

    /// The last lines of the child's output.
    pub async fn log_tail(&self) -> String {
        let (reply, answer) = oneshot::channel();
        if self
            .commands
            .send(Command::LogTail { reply })
            .await
            .is_err()
        {
            return String::new();
        }
        answer.await.unwrap_or_default()
    }
}

/// Reported to the owner, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A message from the child (see [`FromNode`]).
    Message(FromNode),
    /// The child crashed too often. The supervisor stays up and waits for a restart request.
    Crashed {
        label: String,
        reason: String,
        code: Option<i32>,
        log_tail: String,
    },
}

type PendingJobs = (Instant, oneshot::Sender<Vec<Value>>);

/// Runs one child. Create with [`Supervisor::new`], then `tokio::spawn(sup.run())`.
pub struct Supervisor<S: Spawner> {
    spawner: S,
    spec: Spec,
    log: LogSink,
    policy: Policy,
    child: Option<S::Child>,
    started_at: Instant,
    state: State,
    state_tx: watch::Sender<State>,
    events: mpsc::UnboundedSender<Event>,
    commands: mpsc::Receiver<Command>,
    restart_at: Option<Instant>,
    jobs_pending: Option<PendingJobs>,
}

impl<S: Spawner> Supervisor<S> {
    /// Open the log for `spec` under `log_dir` and make the supervisor and its handle.
    pub fn new(
        spawner: S,
        spec: Spec,
        log_dir: &Path,
        events: mpsc::UnboundedSender<Event>,
    ) -> io::Result<(Supervisor<S>, SupervisorHandle)> {
        let log = LogSink::open(log_dir, &spec.log_name)?;
        let (commands_tx, commands) = mpsc::channel(16);
        let (state_tx, state_rx) = watch::channel(State::Stopped);
        let supervisor = Supervisor {
            spawner,
            spec,
            log,
            policy: Policy::new(),
            child: None,
            started_at: Instant::now(),
            state: State::Stopped,
            state_tx,
            events,
            commands,
            restart_at: None,
            jobs_pending: None,
        };
        let handle = SupervisorHandle {
            commands: commands_tx,
            state: state_rx,
        };
        Ok((supervisor, handle))
    }

    /// Run until every handle is dropped; then stop the child.
    pub async fn run(mut self) {
        self.start_child();
        loop {
            let restart_at = self.restart_at;
            let jobs_at = self.jobs_pending.as_ref().map(|(at, _)| *at);
            tokio::select! {
                command = self.commands.recv() => match command {
                    Some(command) => self.on_command(command).await,
                    None => break,
                },
                event = next_event(&mut self.child), if self.child.is_some() => {
                    self.on_child_event(event);
                }
                () = wait_until(restart_at) => {
                    self.restart_at = None;
                    self.start_child();
                }
                () = wait_until(jobs_at) => self.finish_jobs(Vec::new()),
            }
        }
        self.stop_child(STOP_TIMEOUT).await;
    }

    async fn on_command(&mut self, command: Command) {
        match command {
            Command::Restart { reply } => {
                self.stop_child(STOP_TIMEOUT).await;
                self.policy.reset();
                self.start_child();
                let _ = reply.send(());
            }
            Command::Stop { timeout, reply } => {
                self.stop_child(timeout).await;
                let _ = reply.send(());
            }
            Command::ActiveJobs { timeout, reply } => self.query_jobs(timeout, reply),
            Command::LogTail { reply } => {
                let _ = reply.send(self.log.tail_text());
            }
            Command::Send { message } => {
                if let Some(child) = self.child.as_mut() {
                    let _ = child.write_stdin(&message.to_line());
                }
            }
        }
    }

    fn set_state(&mut self, state: State) {
        self.state = state;
        self.state_tx.send_replace(state);
    }

    fn start_child(&mut self) {
        if self.child.is_some() {
            return;
        }
        self.set_state(State::Starting);
        self.started_at = Instant::now();
        match self.spawner.spawn(&self.spec) {
            Ok(child) => {
                let pid = child
                    .pid()
                    .map_or_else(|| "unknown".to_string(), |p| p.to_string());
                self.log.write_line(&format!(
                    "[supervisor] {} started (pid {pid})",
                    self.spec.label
                ));
                self.child = Some(child);
                if !self.spec.announces_ready {
                    self.policy.on_ready();
                    self.set_state(State::Ready);
                }
            }
            Err(error) => {
                self.log.write_line(&format!(
                    "[supervisor] {} could not start: {error}",
                    self.spec.label
                ));
                self.on_unexpected_exit(None);
            }
        }
    }

    fn on_child_event(&mut self, event: ChildEvent) {
        match event {
            ChildEvent::Line(text) => self.on_line(&text),
            ChildEvent::Exited { code } => {
                self.child = None;
                self.finish_jobs(Vec::new());
                let code_text = code.map_or_else(|| "null".to_string(), |c| c.to_string());
                self.log.write_line(&format!(
                    "[supervisor] {} exited (code={code_text})",
                    self.spec.label
                ));
                self.on_unexpected_exit(code);
            }
        }
    }

    fn on_unexpected_exit(&mut self, code: Option<i32>) {
        let now = Instant::now();
        match self.policy.decide(&self.spec.label, self.started_at, now) {
            Decision::Restart { delay } => {
                self.restart_at = Some(now + delay);
                self.set_state(State::Restarting);
            }
            Decision::Crashed { reason, .. } => {
                self.set_state(State::Crashed);
                let _ = self.events.send(Event::Crashed {
                    label: self.spec.label.clone(),
                    reason,
                    code,
                    log_tail: self.log.tail_text(),
                });
            }
        }
    }

    fn on_line(&mut self, text: &str) {
        match channel::decode_line(text) {
            Line::Log(text) => self.log.write_line(&text),
            Line::Message(value) => self.on_message(&value),
        }
    }

    fn on_message(&mut self, value: &Value) {
        let message = match FromNode::parse(value) {
            Ok(message) => message,
            Err(error) => {
                self.log.write_line(&format!(
                    "[supervisor] {}: unrecognised message ({error})",
                    self.spec.label
                ));
                return;
            }
        };
        match &message {
            FromNode::Ready { .. } if self.spec.announces_ready => {
                self.policy.on_ready();
                self.set_state(State::Ready);
            }
            FromNode::ActiveJobs { jobs } => self.finish_jobs(jobs.clone()),
            _ => {}
        }
        let _ = self.events.send(Event::Message(message));
    }

    fn query_jobs(&mut self, timeout: Duration, reply: oneshot::Sender<Vec<Value>>) {
        if self.state != State::Ready {
            let _ = reply.send(Vec::new());
            return;
        }
        let asked = match self.child.as_mut() {
            Some(child) => child
                .write_stdin(&ToNode::QueryActiveJobs.to_line())
                .is_ok(),
            None => false,
        };
        if !asked {
            let _ = reply.send(Vec::new());
            return;
        }
        let deadline = Instant::now() + timeout;
        if let Some((_, earlier)) = self.jobs_pending.replace((deadline, reply)) {
            let _ = earlier.send(Vec::new());
        }
    }

    fn finish_jobs(&mut self, jobs: Vec<Value>) {
        if let Some((_, reply)) = self.jobs_pending.take() {
            let _ = reply.send(jobs);
        }
    }

    /// Stop the child: shutdown request, wait `timeout`, then terminate, then kill the tree.
    async fn stop_child(&mut self, timeout: Duration) {
        self.restart_at = None;
        self.finish_jobs(Vec::new());
        let Some(mut child) = self.child.take() else {
            self.set_state(State::Stopped);
            return;
        };
        let _ = child.write_stdin(&ToNode::Shutdown.to_line());
        let mut exited = self.wait_exit(&mut child, timeout).await;
        if !exited && child.terminate() {
            exited = self.wait_exit(&mut child, KILL_GRACE).await;
        }
        if !exited {
            child.kill_tree();
            exited = self.wait_exit(&mut child, KILL_GRACE).await;
        }
        if !exited {
            self.log.write_line(&format!(
                "[supervisor] {} did not confirm its exit",
                self.spec.label
            ));
        }
        self.set_state(State::Stopped);
    }

    /// Wait for the child to exit, passing its output to the log. False if `timeout` ran out first.
    async fn wait_exit(&mut self, child: &mut S::Child, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            match timeout_at(deadline, child.next_event()).await {
                Err(_) => return false,
                Ok(ChildEvent::Line(text)) => self.on_line(&text),
                Ok(ChildEvent::Exited { .. }) => return true,
            }
        }
    }
}

async fn next_event<C: ChildProcess>(child: &mut Option<C>) -> ChildEvent {
    match child {
        Some(child) => child.next_event().await,
        None => pending().await,
    }
}

async fn wait_until(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => pending().await,
    }
}

// ---- the real child ---------------------------------------------------------

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Starts real processes with tokio.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessSpawner;

/// A real child: its output arrives through a channel, its stdin is written by a task.
pub struct ProcessChild {
    pid: Option<u32>,
    stdin: mpsc::UnboundedSender<String>,
    events: mpsc::UnboundedReceiver<ChildEvent>,
}

impl Spawner for ProcessSpawner {
    type Child = ProcessChild;

    fn spawn(&self, spec: &Spec) -> io::Result<ProcessChild> {
        let mut command = tokio::process::Command::new(&spec.program);
        command
            .args(&spec.args)
            .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        no_window_tokio(&mut command);
        let mut child = command.spawn()?;
        let pid = child.id();

        let (events_tx, events) = mpsc::unbounded_channel();
        let (stdin, mut stdin_rx) = mpsc::unbounded_channel::<String>();
        if let Some(mut pipe) = child.stdin.take() {
            tokio::spawn(async move {
                while let Some(text) = stdin_rx.recv().await {
                    if pipe.write_all(text.as_bytes()).await.is_err() || pipe.flush().await.is_err()
                    {
                        break;
                    }
                }
                // Dropping the pipe closes stdin, which Node reads as "the shell is gone".
            });
        }

        let mut readers = Vec::new();
        if let Some(out) = child.stdout.take() {
            readers.push(tokio::spawn(pump(out, events_tx.clone())));
        }
        if let Some(err) = child.stderr.take() {
            readers.push(tokio::spawn(pump(err, events_tx.clone())));
        }
        tokio::spawn(async move {
            let code = child.wait().await.ok().and_then(|status| status.code());
            // A grandchild may keep a pipe open; do not wait for it for ever.
            for reader in readers {
                let _ = tokio::time::timeout(DRAIN_TIMEOUT, reader).await;
            }
            let _ = events_tx.send(ChildEvent::Exited { code });
        });

        Ok(ProcessChild { pid, stdin, events })
    }
}

async fn pump<R>(reader: R, events: mpsc::UnboundedSender<ChildEvent>)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&buf)
                    .trim_end_matches(['\r', '\n'])
                    .to_string();
                if events.send(ChildEvent::Line(text)).is_err() {
                    break;
                }
            }
        }
    }
}

impl ChildProcess for ProcessChild {
    fn pid(&self) -> Option<u32> {
        self.pid
    }

    fn write_stdin(&mut self, text: &str) -> io::Result<()> {
        self.stdin
            .send(text.to_string())
            .map_err(|_| io::Error::other("the child's stdin is closed"))
    }

    async fn next_event(&mut self) -> ChildEvent {
        self.events
            .recv()
            .await
            .unwrap_or(ChildEvent::Exited { code: None })
    }

    fn terminate(&mut self) -> bool {
        terminate_pid(self.pid)
    }

    fn kill_tree(&mut self) {
        kill_tree_pid(self.pid);
    }
}

#[cfg(windows)]
fn no_window_tokio(command: &mut tokio::process::Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn no_window_tokio(_command: &mut tokio::process::Command) {}

#[cfg(windows)]
fn no_window_std(command: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn no_window_std(_command: &mut std::process::Command) {}

/// Run a helper program quietly and wait for it. True when it exited successfully.
fn run_quietly(program: &str, args: &[String]) -> bool {
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    no_window_std(&mut command);
    command.status().is_ok_and(|s| s.success())
}

#[cfg(unix)]
fn terminate_pid(pid: Option<u32>) -> bool {
    pid.is_some_and(|pid| run_quietly("kill", &["-TERM".to_string(), pid.to_string()]))
}

#[cfg(not(unix))]
fn terminate_pid(_pid: Option<u32>) -> bool {
    false
}

#[cfg(windows)]
fn kill_tree_pid(pid: Option<u32>) {
    if let Some(pid) = pid {
        run_quietly(
            "taskkill",
            &[
                "/PID".to_string(),
                pid.to_string(),
                "/T".to_string(),
                "/F".to_string(),
            ],
        );
    }
}

#[cfg(unix)]
fn kill_tree_pid(pid: Option<u32>) {
    if let Some(pid) = pid {
        run_quietly("kill", &["-KILL".to_string(), pid.to_string()]);
    }
}

#[cfg(not(any(unix, windows)))]
fn kill_tree_pid(_pid: Option<u32>) {}

// ---- tests ------------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    // ---- policy ----

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn backoff_steps_and_then_holds_at_thirty_seconds() {
        let mut policy = Policy::new();
        let base = t0();
        let mut delays = Vec::new();
        // One crash every 20 s: never five inside a minute, so the backoff keeps climbing.
        for i in 0..7u64 {
            let now = base + Duration::from_secs(20 * i);
            match policy.decide("api", now, now) {
                Decision::Restart { delay } => delays.push(delay.as_secs()),
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(delays, vec![1, 2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn five_crashes_inside_the_window_mark_it_crashed() {
        let mut policy = Policy::new();
        let base = t0();
        for i in 0..4u64 {
            let now = base + Duration::from_secs(i);
            assert!(matches!(
                policy.decide("api", now, now),
                Decision::Restart { .. }
            ));
        }
        let now = base + Duration::from_secs(4);
        assert_eq!(
            policy.decide("api", now, now),
            Decision::Crashed {
                reason: "api crashed 5 times in under a minute.".to_string(),
                count: 5
            }
        );
    }

    #[test]
    fn crashes_outside_the_window_do_not_count() {
        let mut policy = Policy::new();
        let base = t0();
        for i in 0..4u64 {
            let now = base + Duration::from_secs(i);
            policy.decide("api", now, now);
        }
        // Well over a minute later the four crashes no longer count, so this is not a fifth.
        let now = base + Duration::from_secs(100);
        assert!(matches!(
            policy.decide("api", now, now),
            Decision::Restart { .. }
        ));
        assert_eq!(policy.crash_times.len(), 1);
    }

    #[test]
    fn a_stable_run_resets_count_and_backoff() {
        let mut policy = Policy::new();
        let base = t0();
        policy.decide("api", base, base);
        let now = base + Duration::from_secs(1);
        policy.decide("api", now, now);
        // This run lasted over a minute: start fresh.
        let now = base + Duration::from_secs(62);
        assert_eq!(
            policy.decide("api", base, now),
            Decision::Restart {
                delay: Duration::from_secs(1)
            }
        );
        assert_eq!(policy.crash_times.len(), 1);
    }

    #[test]
    fn exactly_sixty_seconds_is_not_stable() {
        let mut policy = Policy::new();
        let base = t0();
        policy.decide("api", base, base);
        let now = base + Duration::from_secs(60);
        assert_eq!(
            policy.decide("api", base, now),
            Decision::Restart {
                delay: Duration::from_secs(2)
            }
        );
    }

    #[test]
    fn ready_resets_backoff_but_not_the_crash_count() {
        let mut policy = Policy::new();
        let base = t0();
        policy.decide("api", base, base);
        policy.decide("api", base, base + Duration::from_secs(1));
        policy.on_ready();
        let now = base + Duration::from_secs(2);
        assert_eq!(
            policy.decide("api", now, now),
            Decision::Restart {
                delay: Duration::from_secs(1)
            }
        );
        assert_eq!(policy.crash_times.len(), 3);
    }

    // ---- log ----

    #[test]
    fn log_rotates_into_three_generations() {
        let dir = tempfile::tempdir().unwrap();
        let limits = LogLimits {
            max_bytes: 50,
            generations: 3,
            tail_lines: 3,
        };
        let mut sink = LogSink::open_with(dir.path(), "api.log", limits).unwrap();
        for i in 0..20 {
            sink.write_line(&format!("line-{i:05}"));
        }
        assert!(dir.path().join("api.log").exists());
        assert!(dir.path().join("api.log.1").exists());
        assert!(dir.path().join("api.log.2").exists());
        assert!(dir.path().join("api.log.3").exists());
        assert!(!dir.path().join("api.log.4").exists());
        // Only the last three lines are kept in memory.
        assert_eq!(sink.tail_text(), "line-00017\nline-00018\nline-00019\n");
    }

    #[test]
    fn log_that_is_already_large_rotates_at_startup() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("api.log"), vec![b'x'; 100]).unwrap();
        let limits = LogLimits {
            max_bytes: 50,
            generations: 3,
            tail_lines: 10,
        };
        let mut sink = LogSink::open_with(dir.path(), "api.log", limits).unwrap();
        assert_eq!(file_len(&dir.path().join("api.log")), 0);
        assert_eq!(file_len(&dir.path().join("api.log.1")), 100);
        sink.write_line("fresh");
        assert_eq!(file_len(&dir.path().join("api.log")), 6);
    }

    #[test]
    fn log_appends_across_opens() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut sink = LogSink::open(dir.path(), "api.log").unwrap();
            sink.write_line("first");
        }
        let mut sink = LogSink::open(dir.path(), "api.log").unwrap();
        sink.write_line("second");
        let text = fs::read_to_string(dir.path().join("api.log")).unwrap();
        assert_eq!(text, "first\nsecond\n");
    }

    // ---- supervisor with a fake child ----

    #[derive(Clone, Copy)]
    struct Behaviour {
        exits_on_shutdown: bool,
        exits_on_terminate: bool,
    }

    const GRACEFUL: Behaviour = Behaviour {
        exits_on_shutdown: true,
        exits_on_terminate: true,
    };
    const STUBBORN: Behaviour = Behaviour {
        exits_on_shutdown: false,
        exits_on_terminate: false,
    };

    /// The test's side of one fake child.
    struct Probe {
        events: mpsc::UnboundedSender<ChildEvent>,
        stdin: mpsc::UnboundedReceiver<String>,
        kills: Arc<AtomicUsize>,
        terms: Arc<AtomicUsize>,
    }

    struct FakeChild {
        events_tx: mpsc::UnboundedSender<ChildEvent>,
        events_rx: mpsc::UnboundedReceiver<ChildEvent>,
        stdin: mpsc::UnboundedSender<String>,
        kills: Arc<AtomicUsize>,
        terms: Arc<AtomicUsize>,
        behaviour: Behaviour,
    }

    impl ChildProcess for FakeChild {
        fn pid(&self) -> Option<u32> {
            Some(4242)
        }

        fn write_stdin(&mut self, text: &str) -> io::Result<()> {
            let _ = self.stdin.send(text.to_string());
            if self.behaviour.exits_on_shutdown && text.contains("\"shutdown\"") {
                let _ = self.events_tx.send(ChildEvent::Exited { code: Some(0) });
            }
            Ok(())
        }

        async fn next_event(&mut self) -> ChildEvent {
            self.events_rx
                .recv()
                .await
                .unwrap_or(ChildEvent::Exited { code: None })
        }

        fn terminate(&mut self) -> bool {
            self.terms.fetch_add(1, Ordering::SeqCst);
            if self.behaviour.exits_on_terminate {
                let _ = self.events_tx.send(ChildEvent::Exited { code: Some(143) });
            }
            true
        }

        fn kill_tree(&mut self) {
            self.kills.fetch_add(1, Ordering::SeqCst);
            let _ = self.events_tx.send(ChildEvent::Exited { code: None });
        }
    }

    struct FakeSpawner {
        probes: mpsc::UnboundedSender<Probe>,
        behaviour: Behaviour,
        fail: Arc<AtomicBool>,
    }

    impl Spawner for FakeSpawner {
        type Child = FakeChild;

        fn spawn(&self, _spec: &Spec) -> io::Result<FakeChild> {
            if self.fail.load(Ordering::SeqCst) {
                return Err(io::Error::other("no such program"));
            }
            let (events_tx, events_rx) = mpsc::unbounded_channel();
            let (stdin, stdin_rx) = mpsc::unbounded_channel();
            let kills = Arc::new(AtomicUsize::new(0));
            let terms = Arc::new(AtomicUsize::new(0));
            let _ = self.probes.send(Probe {
                events: events_tx.clone(),
                stdin: stdin_rx,
                kills: kills.clone(),
                terms: terms.clone(),
            });
            Ok(FakeChild {
                events_tx,
                events_rx,
                stdin,
                kills,
                terms,
                behaviour: self.behaviour,
            })
        }
    }

    struct Rig {
        handle: SupervisorHandle,
        probes: mpsc::UnboundedReceiver<Probe>,
        events: mpsc::UnboundedReceiver<Event>,
        fail: Arc<AtomicBool>,
        log_dir: tempfile::TempDir,
    }

    fn spec() -> Spec {
        Spec {
            label: "api".into(),
            program: PathBuf::from("fake-node"),
            args: Vec::new(),
            env: Vec::new(),
            cwd: None,
            log_name: "api.log".into(),
            announces_ready: true,
        }
    }

    fn rig(behaviour: Behaviour, announces_ready: bool) -> Rig {
        let log_dir = tempfile::tempdir().unwrap();
        let (probes_tx, probes) = mpsc::unbounded_channel();
        let (events_tx, events) = mpsc::unbounded_channel();
        let fail = Arc::new(AtomicBool::new(false));
        let spawner = FakeSpawner {
            probes: probes_tx,
            behaviour,
            fail: fail.clone(),
        };
        let mut s = spec();
        s.announces_ready = announces_ready;
        let (sup, handle) = Supervisor::new(spawner, s, log_dir.path(), events_tx).unwrap();
        tokio::spawn(sup.run());
        Rig {
            handle,
            probes,
            events,
            fail,
            log_dir,
        }
    }

    async fn wait_state(handle: &SupervisorHandle, want: State) {
        let mut rx = handle.subscribe();
        tokio::time::timeout(Duration::from_secs(120), rx.wait_for(|s| *s == want))
            .await
            .expect("state never reached")
            .expect("supervisor gone");
    }

    fn ready_line() -> ChildEvent {
        ChildEvent::Line(format!(
            "{}{}",
            channel::PREFIX,
            json!({"type": "ready", "port": 8765, "host": "127.0.0.1", "shareUrls": []})
        ))
    }

    #[tokio::test(start_paused = true)]
    async fn ready_message_sets_ready_and_is_not_logged() {
        let mut rig = rig(GRACEFUL, true);
        let probe = rig.probes.recv().await.unwrap();
        wait_state(&rig.handle, State::Starting).await;
        probe
            .events
            .send(ChildEvent::Line("API listening".into()))
            .unwrap();
        probe.events.send(ready_line()).unwrap();
        wait_state(&rig.handle, State::Ready).await;
        assert_eq!(rig.handle.state(), State::Ready);
        match rig.events.recv().await.unwrap() {
            Event::Message(FromNode::Ready { port, .. }) => assert_eq!(port, Some(8765)),
            other => panic!("unexpected {other:?}"),
        }
        let log = fs::read_to_string(rig.log_dir.path().join("api.log")).unwrap();
        assert!(log.contains("API listening"), "{log}");
        assert!(!log.contains("@@gp"), "{log}");
        assert!(log.contains("[supervisor] api started (pid 4242)"), "{log}");
    }

    #[tokio::test(start_paused = true)]
    async fn running_counts_as_ready_when_the_child_does_not_announce_it() {
        let mut rig = rig(GRACEFUL, false);
        let _probe = rig.probes.recv().await.unwrap();
        wait_state(&rig.handle, State::Ready).await;
    }

    #[tokio::test(start_paused = true)]
    async fn unexpected_exit_restarts_after_the_backoff() {
        let mut rig = rig(GRACEFUL, true);
        let probe = rig.probes.recv().await.unwrap();
        probe
            .events
            .send(ChildEvent::Exited { code: Some(1) })
            .unwrap();
        wait_state(&rig.handle, State::Restarting).await;
        let went_down = Instant::now();
        let _second = rig.probes.recv().await.unwrap();
        let waited = Instant::now() - went_down;
        assert!(waited >= Duration::from_secs(1), "{waited:?}");
        assert!(waited < Duration::from_secs(2), "{waited:?}");
        wait_state(&rig.handle, State::Starting).await;
        let log = fs::read_to_string(rig.log_dir.path().join("api.log")).unwrap();
        assert!(log.contains("[supervisor] api exited (code=1)"), "{log}");
    }

    #[tokio::test(start_paused = true)]
    async fn five_quick_crashes_mark_it_crashed_and_report_the_tail() {
        let mut rig = rig(GRACEFUL, true);
        for i in 0..5 {
            let probe = rig.probes.recv().await.unwrap();
            probe
                .events
                .send(ChildEvent::Line(format!("boom {i}")))
                .unwrap();
            probe
                .events
                .send(ChildEvent::Exited { code: Some(1) })
                .unwrap();
        }
        wait_state(&rig.handle, State::Crashed).await;
        match rig.events.recv().await.unwrap() {
            Event::Crashed {
                label,
                reason,
                code,
                log_tail,
            } => {
                assert_eq!(label, "api");
                assert_eq!(reason, "api crashed 5 times in under a minute.");
                assert_eq!(code, Some(1));
                assert!(log_tail.contains("boom 4"), "{log_tail}");
            }
            other => panic!("unexpected {other:?}"),
        }
        // No further child is started, and a restart request brings it back.
        rig.handle.restart().await;
        let _again = rig.probes.recv().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn spawn_failure_counts_as_a_crash_and_is_retried() {
        let mut rig = rig(GRACEFUL, true);
        rig.fail.store(true, Ordering::SeqCst);
        wait_state(&rig.handle, State::Restarting).await;
        rig.fail.store(false, Ordering::SeqCst);
        let _probe = rig.probes.recv().await.unwrap();
        wait_state(&rig.handle, State::Starting).await;
        let log = fs::read_to_string(rig.log_dir.path().join("api.log")).unwrap();
        assert!(log.contains("api could not start"), "{log}");
    }

    #[tokio::test(start_paused = true)]
    async fn stop_sends_shutdown_and_returns_when_the_child_exits() {
        let mut rig = rig(GRACEFUL, true);
        let mut probe = rig.probes.recv().await.unwrap();
        wait_state(&rig.handle, State::Starting).await;
        rig.handle.stop(STOP_TIMEOUT).await;
        assert_eq!(rig.handle.state(), State::Stopped);
        assert_eq!(
            probe.stdin.recv().await.unwrap(),
            "{\"type\":\"shutdown\"}\n"
        );
        assert_eq!(probe.kills.load(Ordering::SeqCst), 0);
        assert_eq!(probe.terms.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn stop_escalates_to_terminate_then_kill_tree() {
        let mut rig = rig(STUBBORN, true);
        let mut probe = rig.probes.recv().await.unwrap();
        wait_state(&rig.handle, State::Starting).await;
        let before = Instant::now();
        rig.handle.stop(STOP_TIMEOUT).await;
        let took = Instant::now() - before;
        assert!(took >= STOP_TIMEOUT + KILL_GRACE, "{took:?}");
        assert_eq!(rig.handle.state(), State::Stopped);
        assert!(probe.stdin.recv().await.unwrap().contains("shutdown"));
        assert_eq!(probe.terms.load(Ordering::SeqCst), 1);
        assert_eq!(probe.kills.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn restart_stops_the_child_and_starts_a_new_one() {
        let mut rig = rig(GRACEFUL, true);
        let first = rig.probes.recv().await.unwrap();
        wait_state(&rig.handle, State::Starting).await;
        rig.handle.restart().await;
        let _second = rig.probes.recv().await.unwrap();
        assert_eq!(first.kills.load(Ordering::SeqCst), 0);
        wait_state(&rig.handle, State::Starting).await;
    }

    #[tokio::test(start_paused = true)]
    async fn active_jobs_round_trip_through_the_child() {
        let mut rig = rig(GRACEFUL, true);
        let mut probe = rig.probes.recv().await.unwrap();
        probe.events.send(ready_line()).unwrap();
        wait_state(&rig.handle, State::Ready).await;
        let answer = async {
            let line = probe.stdin.recv().await.unwrap();
            assert_eq!(line, "{\"type\":\"query-active-jobs\"}\n");
            probe
                .events
                .send(ChildEvent::Line(format!(
                    "{}{}",
                    channel::PREFIX,
                    json!({"type": "active-jobs", "jobs": [{"id": "backup-1"}]})
                )))
                .unwrap();
        };
        let (jobs, ()) = tokio::join!(rig.handle.active_jobs(Duration::from_millis(1500)), answer);
        assert_eq!(jobs, vec![json!({"id": "backup-1"})]);
    }

    #[tokio::test(start_paused = true)]
    async fn active_jobs_times_out_to_an_empty_list() {
        let mut rig = rig(GRACEFUL, true);
        let probe = rig.probes.recv().await.unwrap();
        probe.events.send(ready_line()).unwrap();
        wait_state(&rig.handle, State::Ready).await;
        let before = Instant::now();
        let jobs = rig.handle.active_jobs(Duration::from_millis(1500)).await;
        assert!(jobs.is_empty());
        assert!(Instant::now() - before >= Duration::from_millis(1500));
    }

    #[tokio::test(start_paused = true)]
    async fn active_jobs_before_ready_is_empty_without_asking() {
        let mut rig = rig(GRACEFUL, true);
        let mut probe = rig.probes.recv().await.unwrap();
        wait_state(&rig.handle, State::Starting).await;
        assert!(rig
            .handle
            .active_jobs(Duration::from_millis(1500))
            .await
            .is_empty());
        assert!(probe.stdin.try_recv().is_err());
    }

    #[tokio::test]
    async fn real_child_output_and_exit_come_through_the_spawner() {
        let (program, args): (&str, Vec<String>) = if cfg!(windows) {
            ("cmd", vec!["/C".into(), "echo hello from child".into()])
        } else {
            ("sh", vec!["-c".into(), "echo hello from child".into()])
        };
        let spec = Spec {
            label: "probe".into(),
            program: PathBuf::from(program),
            args,
            env: vec![("GP_SHELL_CORE_TEST".into(), "1".into())],
            cwd: None,
            log_name: "probe.log".into(),
            announces_ready: false,
        };
        let mut child = ProcessSpawner.spawn(&spec).unwrap();
        assert!(child.pid().is_some());
        let mut lines = Vec::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(30), child.next_event())
                .await
                .expect("the child did not finish")
            {
                ChildEvent::Line(text) => lines.push(text),
                ChildEvent::Exited { code } => {
                    assert_eq!(code, Some(0));
                    break;
                }
            }
        }
        assert!(
            lines.iter().any(|l| l.trim() == "hello from child"),
            "{lines:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn log_tail_is_served_to_the_handle() {
        let mut rig = rig(GRACEFUL, true);
        let probe = rig.probes.recv().await.unwrap();
        probe
            .events
            .send(ChildEvent::Line("hello there".into()))
            .unwrap();
        // Commands and child output are both polled by the actor; give it a turn to take the line first.
        tokio::time::sleep(Duration::from_millis(10)).await;
        let tail = rig.handle.log_tail().await;
        assert!(tail.contains("hello there"), "{tail}");
    }
}
