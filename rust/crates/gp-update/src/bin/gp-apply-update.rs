//! `gp-apply-update <plan.json>`: replaces the app's files with a staged update and starts the new version, or puts the old
//! one back (ADR-016 item 5). It runs from a temporary copy, so the app folder can be replaced under it. No window: the
//! outcome goes to `update-result.json` and the log, both named in the plan.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use gp_update::apply::{self, Hooks};
use gp_update::request::Plan;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// The real processes and clock.
struct SystemHooks;

impl Hooks for SystemHooks {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn local_time(&self) -> DateTime<Local> {
        Local::now()
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn is_running(&self, pid: u32) -> bool {
        let pid = Pid::from_u32(pid);
        refreshed(ProcessesToUpdate::Some(&[pid])).is_some_and(|sys| sys.process(pid).is_some())
    }

    fn app_pids(&self, exe: &Path) -> Vec<u32> {
        let me = std::process::id();
        let Some(sys) = refreshed(ProcessesToUpdate::All) else {
            return Vec::new();
        };
        sys.processes()
            .iter()
            .filter(|(pid, process)| {
                pid.as_u32() != me && process.exe().is_some_and(|path| same_program(path, exe))
            })
            .map(|(pid, _)| pid.as_u32())
            .collect()
    }

    fn kill(&mut self, pid: u32) {
        let pid = Pid::from_u32(pid);
        if let Some(sys) = refreshed(ProcessesToUpdate::Some(&[pid])) {
            if let Some(process) = sys.process(pid) {
                process.kill();
            }
        }
    }

    fn start(&mut self, exe: &Path, args: &[String], cwd: &Path) -> std::io::Result<u32> {
        let child = Command::new(exe)
            .args(args)
            .current_dir(cwd)
            .env_remove("ELECTRON_RUN_AS_NODE")
            .spawn()?;
        Ok(child.id())
    }
}

/// A fresh process table, with the exe paths of the processes in `which`.
fn refreshed(which: ProcessesToUpdate<'_>) -> Option<System> {
    let mut sys = System::new().ok()?;
    sys.refresh_processes_specifics(
        which,
        true,
        ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
    );
    Some(sys)
}

/// The same program? Windows paths compare without case, as the script's `-ieq` did.
fn same_program(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

fn read_plan(path: &Path) -> Result<Plan, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let body = bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(bytes.as_slice());
    serde_json::from_slice(body).map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    let Some(path) = std::env::args_os().nth(1) else {
        return ExitCode::from(1);
    };
    let Ok(plan) = read_plan(Path::new(&path)) else {
        return ExitCode::from(1);
    };
    ExitCode::from(apply::run(&plan, &mut SystemHooks).exit_code())
}
