//! The swap-with-rollback helper: a port of `resources/scripts/apply-update.ps1` (ADR-016 item 5).
//!
//! The steps, in the script's order: wait for the app that asked for the update to exit, close what is still running of
//! this app's own program (only that: a program with another path, such as a game server, is never touched), move the old
//! top level of the app folder into a backup folder by renaming, move the new files in, start the new version and wait for
//! it to write the health file with the new version, and when that does not happen put the old files back and start the old
//! version. Every step that touches the disk retries a rename or waits, as the script did.
//!
//! The processes and the clock come in through [`Hooks`], so every branch is tested here with temporary folders and a fake
//! clock. The real hooks are in the `gp-apply-update` binary.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use serde_json::{json, Value};

use crate::request::{Mode, Plan};

/// The backup folder inside the app folder, as the script names it.
pub const BACKUP_DIR: &str = ".update-backup";
/// Top-level names that an update never replaces or removes.
const NEVER: [&str; 4] = [
    "data",
    ".godlypanel-secrets",
    ".update-backup",
    ".update-write-test",
];
/// The release manifest inside an unpacked update: it is not part of the app.
const MANIFEST_NAME: &str = "update-manifest.json";
/// How often the script looked at things (400 ms), and how long a rename is retried (6 tries, 700 ms apart).
const POLL: Duration = Duration::from_millis(400);
const RENAME_TRIES: u32 = 6;
const RENAME_WAIT: Duration = Duration::from_millis(700);

/// What the helper needs from the operating system. The binary implements it with the real processes and clock.
pub trait Hooks {
    /// A monotonic reading, for deadlines.
    fn now(&self) -> Instant;
    /// Local time, for the log lines and the result file.
    fn local_time(&self) -> DateTime<Local>;
    fn sleep(&mut self, duration: Duration);
    fn is_running(&self, pid: u32) -> bool;
    /// The pids of the processes whose program is `exe` (compared by full path), not counting the helper itself.
    fn app_pids(&self, exe: &Path) -> Vec<u32>;
    fn kill(&mut self, pid: u32);
    /// Start `exe` with `args` in `cwd`, without waiting for it; returns its pid.
    fn start(&mut self, exe: &Path, args: &[String], cwd: &Path) -> io::Result<u32>;
}

/// How the update ended. The exit code is 0 only when the new version is up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Updated,
    RolledBack,
}

impl Outcome {
    pub fn exit_code(self) -> u8 {
        match self {
            Outcome::Updated => 0,
            Outcome::RolledBack => 1,
        }
    }
}

/// Run the update described by `plan`.
pub fn run<H: Hooks>(plan: &Plan, hooks: &mut H) -> Outcome {
    Updater {
        plan,
        hooks,
        moved: Vec::new(),
        placed: Vec::new(),
        undo_failed: false,
    }
    .run()
}

struct Updater<'a, H: Hooks> {
    plan: &'a Plan,
    hooks: &'a mut H,
    /// Top-level names moved from the app folder into the backup, in order.
    moved: Vec<String>,
    /// Top-level names moved from the staged update into the app folder, in order.
    placed: Vec<String>,
    undo_failed: bool,
}

impl<H: Hooks> Updater<'_, H> {
    fn run(&mut self) -> Outcome {
        let plan = self.plan;
        self.log(&format!(
            "Updating {} -> {} ({}) in {}",
            plan.old_version,
            plan.version,
            plan.mode.as_str(),
            plan.app_dir.display()
        ));

        // 1. Let the app finish closing.
        self.wait_for_exit(plan.parent_pid, Duration::from_secs(60));
        self.stop_app_processes(20);

        // 2. Swap by renaming, so each step is instant and can be undone.
        if let Err(reason) = self.swap() {
            self.log(&format!(
                "The swap failed: {reason}. Putting everything back."
            ));
            self.undo_swap();
            self.save_result(
                false,
                &format!(
                    "The new files couldn't be put in place ({reason}), so nothing was changed."
                ),
                true,
            );
            if let Err(e) = self.start_app() {
                self.log(&format!("Could not start the old version again: {e}"));
            }
            return Outcome::RolledBack;
        }

        // 3. Start the new version and wait for it to say it is up.
        let _ = fs::remove_file(&plan.health_file);
        match self.wait_for_health() {
            Ok(()) => {
                self.log("The new version is up.");
                self.save_result(
                    true,
                    &format!("Updated from {} to {}.", plan.old_version, plan.version),
                    false,
                );
                self.remove_cleanup();
                let _ = remove_path(&self.backup());
                Outcome::Updated
            }
            Err(why) => {
                // 4. It didn't come up: put the old version back.
                self.log(&format!(
                    "The new version did not come up ({why}). Going back to {}.",
                    plan.old_version
                ));
                self.stop_app_processes(3);
                self.undo_swap();
                self.save_result(
                    false,
                    &format!(
                        "Version {} didn't start properly ({why}), so {} was put back.",
                        plan.version, plan.old_version
                    ),
                    true,
                );
                if let Err(e) = self.start_app() {
                    self.log(&format!("Could not start the old version again: {e}"));
                }
                self.remove_cleanup();
                Outcome::RolledBack
            }
        }
    }

    fn backup(&self) -> PathBuf {
        self.plan.app_dir.join(BACKUP_DIR)
    }

    fn wait_for_exit(&mut self, pid: u32, timeout: Duration) {
        let deadline = self.hooks.now() + timeout;
        while self.hooks.is_running(pid) && self.hooks.now() < deadline {
            self.hooks.sleep(POLL);
        }
    }

    /// Close what is still running of the app's own program: wait up to `wait_secs` for it to go, then kill what is left.
    fn stop_app_processes(&mut self, wait_secs: u64) {
        let plan = self.plan;
        let deadline = self.hooks.now() + Duration::from_secs(wait_secs);
        while self.hooks.now() < deadline && !self.hooks.app_pids(&plan.exe_path).is_empty() {
            self.hooks.sleep(POLL);
        }
        let left = self.hooks.app_pids(&plan.exe_path);
        if !left.is_empty() {
            self.log(&format!(
                "Closing {} process(es) of the app that were still running.",
                left.len()
            ));
            for pid in left {
                self.hooks.kill(pid);
            }
            self.hooks.sleep(Duration::from_secs(2));
        }
    }

    /// Move the old files to the backup and the new ones in. Returns the reason on failure; the caller undoes it.
    fn swap(&mut self) -> Result<(), String> {
        let plan = self.plan;
        let backup = self.backup();
        if backup.exists() {
            remove_path(&backup).map_err(|e| e.to_string())?;
        }
        fs::create_dir_all(&backup).map_err(|e| e.to_string())?;

        let outgoing: Vec<String> = match plan.mode {
            Mode::App => vec!["resources".to_owned()],
            Mode::Full => list_names(&plan.app_dir)?
                .into_iter()
                .filter(|n| !is_never(n))
                .collect(),
        };
        let incoming: Vec<String> = list_names(&plan.stage_dir)?
            .into_iter()
            .filter(|n| !is_never(n) && !n.eq_ignore_ascii_case(MANIFEST_NAME))
            .collect();
        if incoming.is_empty() {
            return Err("The unpacked update is empty.".to_owned());
        }

        for name in &outgoing {
            if plan.app_dir.join(name).exists() {
                self.move_with_retry(&plan.app_dir.join(name), &backup.join(name))?;
                self.moved.push(name.clone());
            }
        }
        for name in &incoming {
            self.move_with_retry(&plan.stage_dir.join(name), &plan.app_dir.join(name))?;
            self.placed.push(name.clone());
        }
        self.log(&format!("Swapped {} item(s) in.", incoming.len()));
        Ok(())
    }

    /// Put the old files back: remove what was placed, move the backup back, and drop the backup if all of it returned.
    fn undo_swap(&mut self) {
        let plan = self.plan;
        let backup = self.backup();
        let mut placed = std::mem::take(&mut self.placed);
        placed.sort_by(|a, b| b.cmp(a));
        for name in placed {
            if let Err(e) = remove_path(&plan.app_dir.join(&name)) {
                self.log(&format!(
                    "Could not remove the new {name} while undoing: {e}"
                ));
            }
        }
        for name in std::mem::take(&mut self.moved) {
            if let Err(e) = self.move_with_retry(&backup.join(&name), &plan.app_dir.join(&name)) {
                self.undo_failed = true;
                self.log(&format!(
                    "COULD NOT RESTORE {name} from {} : {e}",
                    backup.display()
                ));
            }
        }
        // The backup is only removed once everything in it has gone back; otherwise it is all that is left of the old version.
        if !self.undo_failed {
            let _ = remove_path(&backup);
        }
    }

    fn move_with_retry(&mut self, from: &Path, to: &Path) -> Result<(), String> {
        let mut attempt = 1;
        loop {
            match fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(e) if attempt >= RENAME_TRIES => {
                    return Err(format!("{}: {e}", from.display()))
                }
                Err(_) => {
                    attempt += 1;
                    self.hooks.sleep(RENAME_WAIT);
                }
            }
        }
    }

    /// Start the new version and wait for its health file. Err carries the reason the script would log.
    fn wait_for_health(&mut self) -> Result<(), String> {
        let plan = self.plan;
        let started = self.start_app().map_err(|e| e.to_string())?;
        let deadline = self.hooks.now() + Duration::from_secs(plan.health_timeout_sec);
        while self.hooks.now() < deadline {
            if self.health_says_up() {
                return Ok(());
            }
            if !self.hooks.is_running(started) {
                // A last look: it may have said it was up just as it closed.
                self.hooks.sleep(Duration::from_millis(1500));
                if plan.health_file.exists() {
                    continue;
                }
                return Err("it closed again straight after starting".to_owned());
            }
            self.hooks.sleep(POLL);
        }
        Err(format!(
            "it didn't start within {} seconds",
            plan.health_timeout_sec
        ))
    }

    fn health_says_up(&self) -> bool {
        // A small ordinary file only: on Linux root reads this from a folder the panel's user can write.
        let small = fs::symlink_metadata(&self.plan.health_file)
            .is_ok_and(|m| m.is_file() && m.len() < 4096);
        let Some(text) = small
            .then(|| fs::read_to_string(&self.plan.health_file).ok())
            .flatten()
        else {
            return false;
        };
        let body = text.trim_start_matches('\u{feff}');
        serde_json::from_str::<Value>(body)
            .ok()
            .is_some_and(|health| {
                health.get("version").and_then(Value::as_str) == Some(self.plan.version.as_str())
            })
    }

    fn start_app(&mut self) -> io::Result<u32> {
        let plan = self.plan;
        self.hooks
            .start(&plan.exe_path, &plan.exe_args, &plan.app_dir)
    }

    fn remove_cleanup(&self) {
        for path in &self.plan.cleanup {
            if !path.as_os_str().is_empty() {
                let _ = remove_path(path);
            }
        }
    }

    fn save_result(&mut self, ok: bool, message: &str, rolled_back: bool) {
        let plan = self.plan;
        let at = self
            .hooks
            .local_time()
            .format("%Y-%m-%dT%H:%M:%S%.6f%:z")
            .to_string();
        let result = json!({
            "ok": ok,
            "version": plan.version,
            "from": plan.old_version,
            "message": message,
            "rolledBack": rolled_back,
            "at": at,
        });
        let written = match plan.result_file.parent() {
            Some(dir) => fs::create_dir_all(dir),
            None => Ok(()),
        }
        .and_then(|()| fs::write(&plan.result_file, result.to_string()));
        if let Err(e) = written {
            self.log(&format!("Could not write the result file: {e}"));
        }
    }

    fn log(&mut self, message: &str) {
        let plan = self.plan;
        let line = format!(
            "{} {message}\r\n",
            self.hooks.local_time().format("%Y-%m-%dT%H:%M:%S")
        );
        if let Some(dir) = plan.log_file.parent() {
            let _ = fs::create_dir_all(dir);
        }
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&plan.log_file)
        {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

fn is_never(name: &str) -> bool {
    NEVER.iter().any(|n| n.eq_ignore_ascii_case(name))
}

fn list_names(dir: &Path) -> Result<Vec<String>, String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    entries
        .map(|entry| {
            entry
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .map_err(|e| e.to_string())
        })
        .collect()
}

/// Delete a file or a folder tree; nothing there is not an error.
fn remove_path(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// What a started program does: writes the health file with this version, stays silent, or dies at once.
    enum Start {
        Up(&'static str),
        Silent,
        Dies,
    }

    /// Processes and time that move only when the helper asks: a sleep advances the fake clock, and the old app closes once
    /// the helper has begun to wait for it.
    struct Fake {
        base: Instant,
        elapsed: Duration,
        health_file: PathBuf,
        parent: u32,
        running: Vec<(u32, PathBuf)>,
        killed: Vec<u32>,
        next_pid: u32,
        script: VecDeque<Start>,
    }

    impl Hooks for Fake {
        fn now(&self) -> Instant {
            self.base + self.elapsed
        }

        fn local_time(&self) -> DateTime<Local> {
            Local::now()
        }

        fn sleep(&mut self, duration: Duration) {
            self.elapsed += duration;
            let parent = self.parent;
            self.running.retain(|(pid, _)| *pid != parent);
        }

        fn is_running(&self, pid: u32) -> bool {
            self.running.iter().any(|(p, _)| *p == pid)
        }

        fn app_pids(&self, exe: &Path) -> Vec<u32> {
            self.running
                .iter()
                .filter(|(_, path)| path.as_path() == exe)
                .map(|(pid, _)| *pid)
                .collect()
        }

        fn kill(&mut self, pid: u32) {
            self.killed.push(pid);
            self.running.retain(|(p, _)| *p != pid);
        }

        fn start(&mut self, exe: &Path, _args: &[String], _cwd: &Path) -> io::Result<u32> {
            self.next_pid += 1;
            let pid = self.next_pid;
            match self.script.pop_front().unwrap_or(Start::Silent) {
                Start::Up(version) => {
                    if let Some(dir) = self.health_file.parent() {
                        fs::create_dir_all(dir)?;
                    }
                    fs::write(&self.health_file, json!({ "version": version }).to_string())?;
                    self.running.push((pid, exe.to_path_buf()));
                }
                Start::Silent => self.running.push((pid, exe.to_path_buf())),
                Start::Dies => {}
            }
            Ok(pid)
        }
    }

    struct Scene {
        _root: tempfile::TempDir,
        plan: Plan,
        fake: Fake,
        game: PathBuf,
    }

    const SERVER_FILE: &str = "a game server's files must survive";

    /// An installed app 1.0.0 that is running, with a game server's program in its folder, and a staged update 2.0.0 beside it.
    fn scene(
        mode: Mode,
        stage: impl FnOnce(&Path),
        script: Vec<Start>,
        health_timeout_sec: u64,
    ) -> Scene {
        let root = tempfile::tempdir().expect("temp dir");
        let base = root.path().to_path_buf();
        let app = base.join("app");
        let data = base.join("data");
        let stage_dir = data.join("updates").join("stage-2.0.0");
        let exe = app.join("GodlyPanel.exe");
        let game = app.join("data").join("servers").join("Game.exe");
        let health_file = data.join("state").join("update-health.json");

        write(&app.join("resources").join("main.txt"), "1.0.0");
        write(
            &app.join("resources").join("old-only.txt"),
            "only the old version has this",
        );
        write(&app.join("stale.txt"), "left over from the old version");
        write(
            &app.join("data").join("servers").join("world.sav"),
            SERVER_FILE,
        );
        write(
            &app.join(".godlypanel-secrets").join("secrets.json"),
            "{\"jwtSecret\":\"keep me\"}",
        );
        write(&exe, "old exe");
        write(&game, "a game server");
        fs::create_dir_all(&stage_dir).expect("stage");
        stage(&stage_dir);
        // The old version said it was up when it started.
        write(&health_file, "{\"version\":\"1.0.0\"}");

        let plan = Plan {
            app_dir: app.clone(),
            exe_path: exe.clone(),
            exe_args: vec!["--hidden".to_owned()],
            stage_dir: stage_dir.clone(),
            mode,
            version: "2.0.0".to_owned(),
            old_version: "1.0.0".to_owned(),
            parent_pid: 100,
            data_dir: data.clone(),
            log_file: data.join("logs").join("update.log"),
            result_file: data.join("state").join("update-result.json"),
            health_file: health_file.clone(),
            cleanup: vec![stage_dir.clone()],
            health_timeout_sec,
        };
        let fake = Fake {
            base: Instant::now(),
            elapsed: Duration::ZERO,
            health_file,
            parent: 100,
            running: vec![(100, exe), (900, game.clone())],
            killed: Vec::new(),
            next_pid: 100,
            script: script.into(),
        };
        Scene {
            _root: root,
            plan,
            fake,
            game,
        }
    }

    fn write(path: &Path, text: &str) {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).expect("folder");
        }
        fs::write(path, text).expect("write");
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).expect("read")
    }

    fn result(plan: &Plan) -> Value {
        serde_json::from_str(&read(&plan.result_file)).expect("result json")
    }

    fn stage_new_app(dir: &Path) {
        write(&dir.join("resources").join("main.txt"), "2.0.0");
        write(&dir.join("update-manifest.json"), "{}");
    }

    #[test]
    fn an_app_update_swaps_the_app_in_keeps_the_data_and_tidies_up() {
        let mut s = scene(Mode::App, stage_new_app, vec![Start::Up("2.0.0")], 30);
        let outcome = run(&s.plan, &mut s.fake);

        assert_eq!(outcome, Outcome::Updated);
        assert_eq!(outcome.exit_code(), 0);
        let app = s.plan.app_dir.clone();
        assert_eq!(
            read(&app.join("resources").join("main.txt")),
            "2.0.0",
            "the new files are in place"
        );
        assert!(
            !app.join("resources").join("old-only.txt").exists(),
            "the old resources folder is replaced as a whole"
        );
        assert!(
            !app.join("update-manifest.json").exists(),
            "the release manifest is not part of the app"
        );
        assert!(
            app.join("stale.txt").exists(),
            "an app update leaves everything outside resources alone"
        );
        assert_eq!(
            read(&app.join("data").join("servers").join("world.sav")),
            SERVER_FILE
        );
        assert!(
            !app.join(BACKUP_DIR).exists(),
            "the backup is removed once it worked"
        );
        assert!(!s.plan.stage_dir.exists(), "and so is the unpacked update");
        assert!(
            read(&s.plan.health_file).contains("2.0.0"),
            "the new version is the one running"
        );
        let r = result(&s.plan);
        assert_eq!(r["ok"], true);
        assert_eq!(r["version"], "2.0.0");
        assert_eq!(r["from"], "1.0.0");
        assert_eq!(r["rolledBack"], false);
        assert!(read(&s.plan.log_file).contains("The new version is up."));
    }

    #[test]
    fn a_full_update_replaces_everything_but_data_and_the_secrets() {
        let stage = |dir: &Path| {
            write(&dir.join("GodlyPanel.exe"), "new exe");
            write(&dir.join("resources").join("main.txt"), "2.0.0");
            write(&dir.join("brand-new.txt"), "new in this version");
            write(
                &dir.join("data").join("portable.txt"),
                "must not overwrite the real data folder",
            );
            write(&dir.join("update-manifest.json"), "{}");
        };
        let mut s = scene(Mode::Full, stage, vec![Start::Up("2.0.0")], 30);
        let outcome = run(&s.plan, &mut s.fake);

        assert_eq!(outcome, Outcome::Updated);
        let app = s.plan.app_dir.clone();
        assert_eq!(read(&app.join("GodlyPanel.exe")), "new exe");
        assert_eq!(read(&app.join("resources").join("main.txt")), "2.0.0");
        assert!(app.join("brand-new.txt").exists());
        assert!(
            !app.join("stale.txt").exists(),
            "a file only the old version had is gone"
        );
        assert!(!app.join("update-manifest.json").exists());
        assert_eq!(
            read(&app.join(".godlypanel-secrets").join("secrets.json")),
            "{\"jwtSecret\":\"keep me\"}",
            "the secrets folder is untouched"
        );
        assert_eq!(
            read(&app.join("data").join("servers").join("world.sav")),
            SERVER_FILE,
            "game server files survive"
        );
        assert!(
            !app.join("data").join("portable.txt").exists(),
            "the new package's data folder is ignored"
        );
        assert!(read(&s.plan.health_file).contains("2.0.0"));
    }

    #[test]
    fn it_puts_the_old_version_back_and_starts_it_when_the_new_one_never_says_it_is_up() {
        let stage = |dir: &Path| write(&dir.join("resources").join("main.txt"), "2.0.0");
        let mut s = scene(Mode::App, stage, vec![Start::Silent, Start::Up("1.0.0")], 6);
        let outcome = run(&s.plan, &mut s.fake);

        assert_eq!(outcome, Outcome::RolledBack);
        assert_eq!(outcome.exit_code(), 1);
        let app = s.plan.app_dir.clone();
        assert_eq!(
            read(&app.join("resources").join("main.txt")),
            "1.0.0",
            "the old files are back"
        );
        assert!(app.join("resources").join("old-only.txt").exists());
        assert!(
            !app.join(BACKUP_DIR).exists(),
            "the backup folder is gone once everything is back"
        );
        assert!(
            s.fake.killed.contains(&101),
            "the new version that never came up is closed"
        );
        let r = result(&s.plan);
        assert_eq!(r["ok"], false);
        assert_eq!(r["rolledBack"], true);
        assert!(r["message"]
            .as_str()
            .is_some_and(|m| m.contains("didn't start properly")));
        assert!(
            read(&s.plan.health_file).contains("1.0.0"),
            "the old version is running again"
        );
        assert_eq!(
            read(&app.join("data").join("servers").join("world.sav")),
            SERVER_FILE
        );
    }

    #[test]
    fn it_gives_up_long_before_the_time_it_was_allowed_when_the_new_version_closes_straight_away() {
        let stage = |dir: &Path| write(&dir.join("resources").join("main.txt"), "2.0.0");
        let mut s = scene(Mode::App, stage, vec![Start::Dies, Start::Up("1.0.0")], 60);
        let outcome = run(&s.plan, &mut s.fake);

        assert_eq!(outcome, Outcome::RolledBack);
        assert!(
            s.fake.elapsed < Duration::from_secs(40),
            "gave up after {:?}",
            s.fake.elapsed
        );
        assert!(result(&s.plan)["message"]
            .as_str()
            .is_some_and(|m| m.contains("closed again")));
        assert_eq!(
            read(&s.plan.app_dir.join("resources").join("main.txt")),
            "1.0.0"
        );
    }

    #[test]
    fn it_changes_nothing_when_the_staged_files_are_unusable() {
        let mut s = scene(Mode::App, |_| {}, vec![Start::Up("1.0.0")], 30);
        let outcome = run(&s.plan, &mut s.fake);

        assert_eq!(outcome, Outcome::RolledBack);
        let app = s.plan.app_dir.clone();
        assert_eq!(
            read(&app.join("resources").join("main.txt")),
            "1.0.0",
            "the app is as it was"
        );
        assert!(app.join("resources").join("old-only.txt").exists());
        assert!(!app.join(BACKUP_DIR).exists());
        let r = result(&s.plan);
        assert_eq!(r["ok"], false);
        assert!(r["message"]
            .as_str()
            .is_some_and(|m| m.contains("couldn't be put in place")));
        assert!(read(&s.plan.log_file).contains("The unpacked update is empty."));
        assert!(
            read(&s.plan.health_file).contains("1.0.0"),
            "and the old version is running"
        );
    }

    #[test]
    fn it_never_closes_a_program_whose_path_differs_from_the_app_s_own() {
        let mut s = scene(Mode::App, stage_new_app, vec![Start::Up("2.0.0")], 30);
        let outcome = run(&s.plan, &mut s.fake);

        assert_eq!(outcome, Outcome::Updated);
        assert!(
            !s.fake.killed.contains(&900),
            "a game server in the app folder is not the app"
        );
        assert!(s.fake.is_running(900), "and it is still running");
        assert!(s.game.exists(), "its files are untouched");
    }

    #[test]
    fn it_closes_the_app_s_own_processes_that_are_still_running() {
        let mut s = scene(Mode::App, stage_new_app, vec![Start::Up("2.0.0")], 30);
        // A copy of the old app that did not exit with its parent.
        s.fake.running.push((150, s.plan.exe_path.clone()));
        let outcome = run(&s.plan, &mut s.fake);

        assert_eq!(outcome, Outcome::Updated);
        assert!(
            s.fake.killed.contains(&150),
            "the leftover copy of this app is closed"
        );
    }
}
