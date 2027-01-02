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

/// The Linux system install: run by systemd as root when the panel leaves a request (`gp_update::linux`). The environment is
/// the root-owned unit's, never the panel's.
#[cfg(unix)]
mod system {
    use super::{apply, ExitCode, SystemHooks};
    use chrono::{DateTime, Local};
    use gp_update::apply::Hooks;
    use gp_update::{linux, manifest};
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// Stands for "the panel's service" where the swap asks for a process id.
    const SERVICE: u32 = u32::MAX - 1;

    struct ServiceHooks(String);

    impl ServiceHooks {
        fn systemctl(&self, verb: &str) -> bool {
            Command::new("systemctl")
                .args([verb, "--quiet", &self.0])
                .status()
                .is_ok_and(|s| s.success())
        }
    }

    impl Hooks for ServiceHooks {
        fn now(&self) -> Instant {
            SystemHooks.now()
        }
        fn local_time(&self) -> DateTime<Local> {
            SystemHooks.local_time()
        }
        fn sleep(&mut self, duration: Duration) {
            SystemHooks.sleep(duration);
        }
        fn is_running(&self, pid: u32) -> bool {
            pid == SERVICE && self.systemctl("is-active")
        }
        fn app_pids(&self, _exe: &Path) -> Vec<u32> {
            if self.systemctl("is-active") {
                vec![SERVICE]
            } else {
                Vec::new()
            }
        }
        fn kill(&mut self, _pid: u32) {
            self.systemctl("stop");
        }
        fn start(&mut self, _exe: &Path, _args: &[String], _cwd: &Path) -> io::Result<u32> {
            if self.systemctl("start") {
                Ok(SERVICE)
            } else {
                Err(io::Error::other("the service didn't start"))
            }
        }
    }

    fn setting(name: &str, default: &str) -> String {
        std::env::var(name)
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| default.to_owned())
    }

    pub fn run() -> ExitCode {
        let paths = linux::Paths {
            app_dir: PathBuf::from(setting("GP_UPDATE_APP_DIR", "/opt/godlypanel")),
            data_dir: PathBuf::from(setting("GP_UPDATE_DATA_DIR", "/var/lib/godlypanel")),
            state_dir: PathBuf::from(setting("GP_UPDATE_STATE_DIR", "/var/lib/godlypanel-update")),
        };
        // First of all, or systemd would start this again for the same request.
        if std::fs::remove_file(paths.inbox().join(gp_update::REQUEST)).is_err() {
            return ExitCode::from(1);
        }
        let keys = manifest::trusted_keys(std::env::var("GHP_UPDATE_PUBLIC_KEY").ok().as_deref());
        let mut hooks = ServiceHooks(setting("GP_UPDATE_SERVICE", "godlypanel"));
        let plan = match linux::prepare(&paths, &keys) {
            Ok(plan) => plan,
            Err(why) => {
                let _ = std::fs::remove_dir_all(paths.work_dir());
                let result = serde_json::json!({
                    "ok": false, "version": "", "from": "", "message": why, "rolledBack": false,
                    "at": hooks.local_time().to_rfc3339(),
                });
                let _ = std::fs::write(
                    paths.state_dir.join("update-result.json"),
                    result.to_string(),
                );
                eprintln!("{why}");
                return ExitCode::from(1);
            }
        };
        hooks.systemctl("stop");
        ExitCode::from(apply::run(&plan, &mut hooks).exit_code())
    }
}

fn main() -> ExitCode {
    let Some(path) = std::env::args_os().nth(1) else {
        return ExitCode::from(1);
    };
    #[cfg(unix)]
    if path == "--linux-system" {
        return system::run();
    }
    let Ok(plan) = read_plan(Path::new(&path)) else {
        return ExitCode::from(1);
    };
    ExitCode::from(apply::run(&plan, &mut SystemHooks).exit_code())
}
