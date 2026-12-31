//! Listing processes and sampling their CPU and memory.

use std::path::PathBuf;
use std::time::Duration;

use sysinfo::{ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System, UpdateKind};

use crate::ports::listening_ports_by_pid;

/// One running process. `start_time` (seconds since the epoch) is what tells a recycled pid from the original process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    pub pid: u32,
    pub parent: Option<u32>,
    /// The program's file name (`Server.exe`, `java`). From the executable path when known, else the system's short name.
    pub name: String,
    pub exe: Option<PathBuf>,
    pub command_line: Option<String>,
    pub start_time: u64,
}

/// CPU and memory of one process, in the units the panel shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub pid: u32,
    pub name: String,
    /// Percent of the whole machine (one fully busy core on 8 cores is 12.5), as Task Manager shows it.
    pub cpu_percent: f64,
    pub ram_mb: f64,
    pub command_line: Option<String>,
    pub listening_ports: Vec<u16>,
}

fn refresh_kind() -> ProcessRefreshKind {
    ProcessRefreshKind::nothing()
        .with_exe(UpdateKind::Always)
        .with_cmd(UpdateKind::Always)
        .with_cpu()
        .with_memory()
}

/// A fresh system handle; `None` when the OS would not give one (then every answer below is empty).
fn new_system() -> Option<System> {
    System::new().ok()
}

fn snapshot() -> Option<System> {
    let mut sys = new_system()?;
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind());
    Some(sys)
}

/// A program running under Wine: its Windows file name and its command line with Unix paths. `loader` is the file name of
/// the real program (`wine64`), `cmd` its arguments, the first being the Windows path (`Z:\\...` is the Unix root).
fn wine_program(loader: &str, cmd: &[String]) -> Option<(String, String)> {
    if !matches!(
        loader,
        "wine" | "wine64" | "wine-preloader" | "wine64-preloader"
    ) {
        return None;
    }
    let first = cmd.first()?.replace('\\', "/");
    if !first.to_ascii_lowercase().ends_with(".exe") {
        return None;
    }
    let name = first.rsplit('/').next()?.to_string();
    let path = first
        .strip_prefix("Z:")
        .or_else(|| first.strip_prefix("z:"))
        .unwrap_or(&first);
    let line = std::iter::once(path)
        .chain(cmd.iter().skip(1).map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    Some((name, line))
}

fn info_of(process: &sysinfo::Process) -> Option<ProcInfo> {
    // A thread is part of a program, not one of its own.
    if process.thread_kind().is_some() {
        return None;
    }
    // A zombie is already dead; it only waits for its parent to collect it.
    if matches!(process.status(), ProcessStatus::Zombie) {
        return None;
    }
    let exe = process.exe().map(|p| p.to_path_buf());
    let name = exe
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| process.name().to_string_lossy().into_owned());
    if name.is_empty() {
        return None;
    }
    let command_line = {
        let parts: Vec<String> = process
            .cmd()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        (!parts.is_empty()).then(|| parts.join(" "))
    };
    let args: Vec<String> = process
        .cmd()
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let (name, command_line) = match wine_program(&name, &args) {
        Some((windows_name, line)) => (windows_name, Some(line)),
        None => (name, command_line),
    };
    Some(ProcInfo {
        pid: process.pid().as_u32(),
        parent: process.parent().map(|p| p.as_u32()),
        name,
        exe,
        command_line,
        start_time: process.start_time(),
    })
}

/// Every running process.
pub fn list_processes() -> Vec<ProcInfo> {
    snapshot().map_or_else(Vec::new, |sys| {
        sys.processes().values().filter_map(info_of).collect()
    })
}

/// Running processes whose file name is `name`, ignoring case. A name with path characters never matches.
pub fn find_by_name(name: &str) -> Vec<ProcInfo> {
    try_find_by_name(name).unwrap_or_default()
}

/// Like [`find_by_name`], but `None` when the process listing itself failed: that is not the same as "nothing is running".
pub fn try_find_by_name(name: &str) -> Option<Vec<ProcInfo>> {
    let safe = !name.is_empty()
        && name.len() <= 80
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ' ' | '-'));
    if !safe {
        return Some(Vec::new());
    }
    let wanted = name.to_lowercase();
    let sys = snapshot()?;
    Some(
        sys.processes()
            .values()
            .filter_map(info_of)
            .filter(|p| p.name.to_lowercase() == wanted)
            .collect(),
    )
}

/// The process with this id, or `None` when there is none.
pub fn process(pid: u32) -> Option<ProcInfo> {
    let mut sys = new_system()?;
    let pid = sysinfo::Pid::from_u32(pid);
    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, refresh_kind());
    sys.process(pid).and_then(info_of)
}

/// The program name of the process with this id.
pub fn image_name_of(pid: u32) -> Option<String> {
    process(pid).map(|p| p.name)
}

/// CPU and memory of every process, measured over about a second. Blocks that long: call it from `spawn_blocking`.
pub fn sample_processes() -> Vec<Sample> {
    let Some(mut sys) = new_system() else {
        return Vec::new();
    };
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind());
    // sysinfo needs two readings a little apart to work out a CPU rate.
    std::thread::sleep(Duration::from_millis(1000));
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind());
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
    let by_pid = listening_ports_by_pid();
    sys.processes()
        .values()
        .filter_map(|p| {
            let info = info_of(p)?;
            Some(Sample {
                pid: info.pid,
                name: info.name,
                cpu_percent: round1(f64::from(p.cpu_usage()).max(0.0) / cores),
                ram_mb: round1(p.memory() as f64 / 1_048_576.0),
                command_line: info.command_line,
                listening_ports: by_pid.get(&info.pid).cloned().unwrap_or_default(),
            })
        })
        .collect()
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn finds_this_very_process() {
        let me = std::process::id();
        let info = process(me).expect("own process is listed");
        assert_eq!(info.pid, me);
        assert!(info.exe.is_some());
        assert!(list_processes().iter().any(|p| p.pid == me));
        assert!(find_by_name(&info.name).iter().any(|p| p.pid == me));
        assert_eq!(image_name_of(me).as_deref(), Some(info.name.as_str()));
    }

    /// Linux lists every thread beside its process; counting them multiplies a server's memory and matches.
    #[test]
    fn threads_are_not_listed_as_programs() {
        let (hold, wait) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || wait.recv());
        let me = process(std::process::id()).expect("own process is listed");
        let mine: Vec<u32> = list_processes()
            .into_iter()
            .filter(|p| p.exe == me.exe)
            .map(|p| p.pid)
            .collect();
        drop(hold);
        let _ = worker.join();
        assert_eq!(mine, [std::process::id()]);
    }

    /// Under Wine the program is Wine's loader; the server is named by its first argument, a `Z:` path.
    #[test]
    fn a_program_under_wine_is_known_by_its_windows_name() {
        let cmd = [
            "Z:\\srv\\a\\Win64\\Server.exe".to_string(),
            "Map?x=1".to_string(),
        ];
        assert_eq!(
            wine_program("wine64", &cmd),
            Some((
                "Server.exe".to_string(),
                "/srv/a/Win64/Server.exe Map?x=1".to_string()
            ))
        );
        assert_eq!(wine_program("java", &cmd), None);
        assert_eq!(
            wine_program("wine64", &["/usr/lib/wine/wineserver64".to_string()]),
            None
        );
    }

    #[test]
    fn unsafe_names_match_nothing() {
        assert!(find_by_name("").is_empty());
        assert!(find_by_name("a/b").is_empty());
        assert!(find_by_name("x'; drop").is_empty());
    }

    #[test]
    fn a_missing_process_is_none() {
        // The highest pid either OS hands out is far below this.
        assert!(process(u32::MAX - 1).is_none());
    }
}
