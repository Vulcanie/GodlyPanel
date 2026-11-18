//! A stand-in for SteamCMD, for the gp-install tests. Std only. It writes nothing outside its own folder.
//!
//! Its behaviour comes from files beside the executable (each test copies this binary into its own folder):
//! - `scenario.txt`: comma-separated steps, one per `+app_update` run. The last step repeats.
//! - `runs.txt`: how many `+app_update` runs have happened. This program keeps it.
//! - `app_info.txt`: printed for `+app_info_print` runs.
//!
//! Steps: `success` (progress, then the closing line, exit 0), `uptodate` (the same with "already up to date"),
//! `missing` (first-run "Missing configuration", exit 8), `error` (an `ERROR!` line, exit 1), `unconfirmed` (exit 0
//! with no closing line), `transient` (`Error! App ... after update job`, exit 6), `hang` (starts a grandchild that
//! sleeps, writes its pid to `grandchild.pid`, then sleeps itself).
//!
//! `--sleeper` sleeps for ten minutes; `hang` runs it as the grandchild.

use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::thread;
use std::time::Duration;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--sleeper") {
        thread::sleep(Duration::from_secs(600));
        finish(0);
    }

    let dir = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));

    if args.iter().any(|arg| arg == "+app_info_print") {
        if let Ok(text) = fs::read_to_string(dir.join("app_info.txt")) {
            print!("{text}");
        }
        finish(0);
    }

    let Some(position) = args.iter().position(|arg| arg == "+app_update") else {
        println!("Redirecting stderr to 'steamcmd\\logs\\stderr.txt'");
        println!("Steam Console Client (c) Valve Corporation");
        finish(0);
    };
    let app = args.get(position + 1).cloned().unwrap_or_default();

    match next_step(&dir).as_str() {
        "success" => {
            progress(&app);
            println!("Success! App '{app}' fully installed.");
            finish(0);
        }
        "uptodate" => {
            progress(&app);
            println!("Success! App '{app}' already up to date.");
            finish(0);
        }
        "missing" => {
            println!("Missing configuration");
            finish(8);
        }
        "error" => {
            println!("Redirecting stderr to 'steamcmd\\logs\\stderr.txt'");
            println!("ERROR! Disk write failure (28)");
            finish(1);
        }
        "unconfirmed" => {
            println!("Loading Steam API...OK");
            finish(0);
        }
        "transient" => {
            println!("Error! App '{app}' state is 0x202 after update job.");
            finish(6);
        }
        "hang" => {
            if let Ok(child) = Command::new(env::current_exe().unwrap_or_default())
                .arg("--sleeper")
                .spawn()
            {
                let _ = fs::write(dir.join("grandchild.pid"), child.id().to_string());
            }
            print!("Update state (0x61) downloading, progress: 10.00 (100 / 1000)\r");
            io::stdout().flush().ok();
            loop {
                thread::sleep(Duration::from_secs(600));
            }
        }
        _ => finish(2),
    }
}

/// Prints a progress run the way SteamCMD does: redrawn with carriage returns, then a final line.
fn progress(app: &str) {
    let _ = app;
    print!("Update state (0x61) downloading, progress: 20.00 (100 / 500)\r");
    print!("Update state (0x61) downloading, progress: 45.20 (226 / 500)\r");
    println!("Update state (0x61) downloading, progress: 100.00 (500 / 500)");
}

/// The step for this run, from `scenario.txt`; counts the run in `runs.txt`.
fn next_step(dir: &Path) -> String {
    let scenario = fs::read_to_string(dir.join("scenario.txt")).unwrap_or_default();
    let steps: Vec<&str> = scenario
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let runs_file = dir.join("runs.txt");
    let runs: usize = fs::read_to_string(&runs_file)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0);
    let _ = fs::write(&runs_file, (runs + 1).to_string());
    match steps.get(runs).or_else(|| steps.last()) {
        Some(step) => (*step).to_string(),
        None => "success".to_string(),
    }
}

fn finish(code: i32) -> ! {
    let _ = io::stdout().flush();
    process::exit(code)
}
