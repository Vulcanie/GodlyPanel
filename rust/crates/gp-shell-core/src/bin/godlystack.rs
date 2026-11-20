//! `godlystack`: the headless stack runner (ADR-016). Runs the stack's children with the desktop shell's
//! restart policy, holds the instance lock, and stops the children on Ctrl-C or SIGTERM. No window.
//!
//! Flags: `--stack node|rust` (default: `GHP_STACK`, else node), `--service` (system folders on Linux),
//! `--data-dir <path>` or `--data-dir=<path>` (or `GHP_DATA_DIR`). Other environment: `GHP_NODE` (the
//! Node binary), `GHP_SERVER_ENTRY` (`src/server/index.js`), `GHP_GODLYD` (the godlyd binary).

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use gp_shell_core::channel::FromNode;
use gp_shell_core::lock::{InstanceLock, LockError};
use gp_shell_core::paths::{self, Env};
use gp_shell_core::stack::{self, Stack, StackConfig, API_LABEL};
use gp_shell_core::supervisor::{
    Event, ProcessSpawner, Supervisor, SupervisorHandle, STOP_TIMEOUT,
};
use tokio::sync::mpsc;

/// How long the stop waits for the API to name its running jobs.
const JOBS_TIMEOUT: Duration = Duration::from_millis(1500);
/// Crash log lines printed after a crash.
const TAIL_PRINTED: usize = 20;

#[derive(Debug, Default)]
struct Flags {
    stack: Option<Stack>,
    service: bool,
    help: bool,
}

/// Read the flags. `--data-dir` is skipped here (the paths module reads it).
fn parse_flags(args: &[String]) -> Result<Flags, String> {
    let mut flags = Flags::default();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--stack=") {
            flags.stack = Some(value.parse()?);
        } else if arg == "--stack" {
            let value = iter.next().ok_or("--stack needs a value: node or rust")?;
            flags.stack = Some(value.parse()?);
        } else if arg == "--service" {
            flags.service = true;
        } else if arg == "--data-dir" {
            iter.next();
        } else if arg.starts_with("--data-dir=") {
            // Handled by the paths module.
        } else if arg == "--help" || arg == "-h" {
            flags.help = true;
        } else {
            return Err(format!("unknown argument `{arg}` (see --help)"));
        }
    }
    Ok(flags)
}

fn print_help() {
    eprintln!(
        "godlystack: runs the GodlyPanel stack without a window\n\n\
         usage: godlystack [--stack node|rust] [--service] [--data-dir <path>]\n\n\
         --stack node|rust   node (default): the API on the public port; rust: godlyd on the public port in front of the API\n\
         --service           Linux: use the system folders (/var/lib/godlypanel, /etc/godlypanel)\n\
         --data-dir <path>   the data folder (or GHP_DATA_DIR)"
    );
}

fn describe_lock(error: LockError) -> String {
    match error {
        LockError::Held { pid } => {
            let who = pid.map_or_else(|| "unknown".to_string(), |p| p.to_string());
            format!("another GodlyPanel is already using this data folder (pid {who})")
        }
        LockError::Io(err) => format!("cannot take the instance lock: {err}"),
    }
}

fn report(message: FromNode) {
    match message {
        FromNode::Notify { title, body } => eprintln!(
            "[notify] {}: {}",
            title.as_deref().unwrap_or("GodlyPanel"),
            body.as_deref().unwrap_or("")
        ),
        FromNode::Ready { port, .. } => eprintln!("godlystack: the API is ready (port {port:?})"),
        FromNode::BindError { code, port } => eprintln!(
            "godlystack: the API could not bind port {port:?} ({})",
            code.as_deref().unwrap_or("unknown error")
        ),
        FromNode::ApplyUpdate { version, .. } => eprintln!(
            "godlystack: an update to {} was offered; a headless stack does not apply updates",
            version.as_deref().unwrap_or("an unknown version")
        ),
        // A headless host has no sign-in item, and jobs are only read when stopping.
        FromNode::StartupSettings { .. } | FromNode::ActiveJobs { .. } => {}
    }
}

fn start_config(env: &Env, data_dir: PathBuf, secrets: Option<PathBuf>, port: u16) -> StackConfig {
    let exe_dir = env.exe_dir();
    let godlyd_name = if cfg!(windows) {
        "godlyd.exe"
    } else {
        "godlyd"
    };
    StackConfig {
        data_dir,
        resource_root: paths::resolve_resource_root(env),
        secrets_dir: secrets,
        port,
        app_version: env
            .var("GHP_APP_VERSION")
            .map_or_else(|| env!("CARGO_PKG_VERSION").to_string(), str::to_string),
        // The shell applies updates; a headless stack has none to hand over.
        self_update: false,
        app_dir: exe_dir.clone(),
        app_exe: env.exe_path.clone(),
        node: env
            .var("GHP_NODE")
            .map_or_else(|| PathBuf::from("node"), PathBuf::from),
        server_entry: env.var("GHP_SERVER_ENTRY").map_or_else(
            || exe_dir.join("src").join("server").join("index.js"),
            PathBuf::from,
        ),
        godlyd: env
            .var("GHP_GODLYD")
            .map_or_else(|| exe_dir.join(godlyd_name), PathBuf::from),
    }
}

/// The termination signal on Unix; on other systems it never fires (Ctrl-C still works).
#[cfg(unix)]
type TermStream = Option<tokio::signal::unix::Signal>;
#[cfg(not(unix))]
type TermStream = Option<()>;

#[cfg(unix)]
fn term_stream() -> TermStream {
    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok()
}

#[cfg(not(unix))]
fn term_stream() -> TermStream {
    None
}

#[cfg(unix)]
async fn recv_terminate(stream: &mut TermStream) {
    match stream {
        Some(stream) => {
            stream.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}

#[cfg(not(unix))]
async fn recv_terminate(_stream: &mut TermStream) {
    std::future::pending::<()>().await;
}

async fn run() -> Result<ExitCode, String> {
    let mut env = Env::from_process();
    let flags = parse_flags(&env.args)?;
    if flags.help {
        print_help();
        return Ok(ExitCode::SUCCESS);
    }
    env.service = flags.service;
    let stack = match flags.stack {
        Some(stack) => stack,
        None => match env.var("GHP_STACK") {
            Some(name) => name.parse::<Stack>()?,
            None => Stack::Node,
        },
    };

    let data = paths::resolve_data_dir(&env);
    fs::create_dir_all(&data.dir)
        .map_err(|e| format!("cannot create {}: {e}", data.dir.display()))?;
    let _lock = InstanceLock::acquire(&data.dir).map_err(describe_lock)?;
    let secrets = paths::resolve_secrets_dir(&env, &data);
    let port = stack::read_configured_port(&data.dir);
    let cfg = start_config(&env, data.dir.clone(), secrets, port);
    let specs = stack::build_specs(stack, &cfg).map_err(|e| e.to_string())?;

    let logs = data.dir.join("logs");
    let (events_tx, mut events) = mpsc::unbounded_channel();
    let mut handles: Vec<(String, SupervisorHandle)> = Vec::new();
    for spec in specs {
        let label = spec.label.clone();
        let (supervisor, handle) = Supervisor::new(ProcessSpawner, spec, &logs, events_tx.clone())
            .map_err(|e| format!("cannot open the log for {label}: {e}"))?;
        tokio::spawn(supervisor.run());
        handles.push((label, handle));
    }
    drop(events_tx);
    eprintln!(
        "godlystack: {stack} stack on port {port}, data in {}",
        data.dir.display()
    );

    let mut term = term_stream();
    let exit = loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                eprintln!("godlystack: Ctrl-C, stopping");
                break ExitCode::SUCCESS;
            }
            () = recv_terminate(&mut term) => {
                eprintln!("godlystack: terminated, stopping");
                break ExitCode::SUCCESS;
            }
            event = events.recv() => match event {
                Some(Event::Message(message)) => report(message),
                Some(Event::Crashed { label, reason, log_tail, .. }) => {
                    eprintln!("godlystack: {label}: {reason}");
                    let lines: Vec<&str> = log_tail.lines().collect();
                    for line in lines.iter().skip(lines.len().saturating_sub(TAIL_PRINTED)) {
                        eprintln!("  {line}");
                    }
                    break ExitCode::FAILURE;
                }
                None => break ExitCode::FAILURE,
            }
        }
    };

    if let Some((_, api)) = handles.iter().find(|(label, _)| label == API_LABEL) {
        let jobs = api.active_jobs(JOBS_TIMEOUT).await;
        if !jobs.is_empty() {
            eprintln!(
                "godlystack: {} job(s) still running; stopping anyway",
                jobs.len()
            );
        }
    }
    // The front end first, so nothing new reaches the API while it stops.
    for (label, handle) in handles.iter().rev() {
        handle.stop(STOP_TIMEOUT).await;
        eprintln!("godlystack: {label} stopped");
    }
    Ok(exit)
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => code,
        Err(message) => {
            eprintln!("godlystack: {message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn flags_parse_both_forms_and_skip_data_dir() {
        let f = parse_flags(&args(&["--stack", "rust", "--service", "--data-dir", "/x"])).unwrap();
        assert_eq!(f.stack, Some(Stack::Rust));
        assert!(f.service);
        let f = parse_flags(&args(&["--stack=node", "--data-dir=/y"])).unwrap();
        assert_eq!(f.stack, Some(Stack::Node));
        assert!(!f.service);
    }

    #[test]
    fn bad_flags_are_reported() {
        assert!(parse_flags(&args(&["--stack", "both"])).is_err());
        assert!(parse_flags(&args(&["--stack"])).is_err());
        assert!(parse_flags(&args(&["--nope"])).is_err());
        assert!(parse_flags(&args(&["--help"])).unwrap().help);
    }

    #[test]
    fn describe_lock_names_the_holder_when_known() {
        assert!(describe_lock(LockError::Held { pid: Some(77) }).contains("pid 77"));
        assert!(describe_lock(LockError::Held { pid: None }).contains("unknown"));
    }
}
