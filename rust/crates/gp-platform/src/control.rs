//! Asking a process to stop, and making it.

use std::io;
use std::process::{Command, Stdio};

use crate::procs::list_processes;

/// Ask the process to close (`force` false) or end it and everything it started (`force` true).
/// Windows: `taskkill` (a close request, or `/T /F`). Linux: SIGTERM or SIGKILL, to the whole process group when the
/// process leads one (which servers the panel started do), so a launcher script's children stop too.
pub fn terminate(pid: u32, force: bool) -> io::Result<()> {
    platform_terminate(pid, force)
}

/// End a process and every descendant of it, without waiting.
pub fn kill_tree(pid: u32) {
    let all = list_processes();
    // Children first, so a parent cannot respawn what we just killed.
    let mut order = Vec::new();
    collect_descendants(pid, &all, &mut order, 0);
    order.push(pid);
    for id in order {
        let _ = platform_terminate_single(id);
    }
}

fn collect_descendants(pid: u32, all: &[crate::ProcInfo], out: &mut Vec<u32>, depth: usize) {
    // Depth guard: a corrupted parent loop must not recurse forever.
    if depth > 64 {
        return;
    }
    for child in all.iter().filter(|p| p.parent == Some(pid) && p.pid != pid) {
        collect_descendants(child.pid, all, out, depth + 1);
        out.push(child.pid);
    }
}

#[cfg(windows)]
fn platform_terminate(pid: u32, force: bool) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = Command::new("taskkill");
    cmd.arg("/PID").arg(pid.to_string());
    if force {
        cmd.args(["/T", "/F"]);
    }
    let out = cmd
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ))
    }
}

#[cfg(windows)]
fn platform_terminate_single(pid: u32) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|_| ())
}

#[cfg(unix)]
fn platform_terminate(pid: u32, force: bool) -> io::Result<()> {
    let signal = if force { "KILL" } else { "TERM" };
    // A process the panel started leads its own group; signal the group so wrapper scripts and their children stop together.
    if leads_its_group(pid) {
        let status = Command::new("kill")
            .args([&format!("-{signal}"), "--", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if status.is_ok_and(|s| s.success()) {
            return Ok(());
        }
    }
    signal_one(pid, force)
}

#[cfg(unix)]
fn platform_terminate_single(pid: u32) -> io::Result<()> {
    signal_one(pid, true)
}

#[cfg(unix)]
fn signal_one(pid: u32, force: bool) -> io::Result<()> {
    let sys_pid = sysinfo::Pid::from_u32(pid);
    let mut sys = sysinfo::System::new().map_err(io::Error::other)?;
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[sys_pid]), true);
    let process = sys
        .process(sys_pid)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such process"))?;
    let signal = if force {
        sysinfo::Signal::Kill
    } else {
        sysinfo::Signal::Term
    };
    match process.kill_with(signal) {
        Some(true) => Ok(()),
        Some(false) => Err(io::Error::other("the signal could not be sent")),
        None => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "signals are not supported here",
        )),
    }
}

/// True when `pid` is the leader of its own process group (field 5 of `/proc/<pid>/stat` equals the pid).
#[cfg(unix)]
fn leads_its_group(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|text| parse_pgrp(&text))
        == Some(pid)
}

/// The group id from a `/proc/<pid>/stat` line. The program name sits in parentheses and may contain spaces, so split after the last `)`.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn parse_pgrp(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // After the name: state, ppid, pgrp, ...
    rest.split_whitespace().nth(2)?.parse().ok()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn parses_the_group_from_a_stat_line_with_spaces_in_the_name() {
        assert_eq!(
            parse_pgrp("123 (Game Server (x)) S 1 123 123 0 -1"),
            Some(123)
        );
        assert_eq!(parse_pgrp("garbage"), None);
    }

    /// A long-running harmless program on either OS.
    fn long_sleep() -> std::process::Child {
        #[cfg(windows)]
        {
            Command::new("ping")
                .args(["-n", "60", "127.0.0.1"])
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        }
        #[cfg(unix)]
        {
            Command::new("sleep").arg("60").spawn().unwrap()
        }
    }

    #[test]
    fn force_terminate_ends_a_real_process() {
        let mut child = long_sleep();
        terminate(child.id(), true).unwrap();
        let status = child.wait().unwrap();
        assert!(!status.success());
    }

    #[test]
    fn kill_tree_ends_a_real_process() {
        let mut child = long_sleep();
        kill_tree(child.id());
        let status = child.wait().unwrap();
        assert!(!status.success());
    }
}
