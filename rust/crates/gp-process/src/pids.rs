//! The process id of each server the panel started itself, in `<data>/state/server-pids.json`.
//!
//! The file has the shape `windowlessLauncher.js` writes: `{ "<server name>": { "pid", "exe", "at" } }`, where
//! `exe` is the program's file name. The Rust side adds an optional `start` (the process start time) which
//! Node ignores. Every change re-reads the file, edits only the one server's key, and writes it back, so
//! entries written by Node, and keys this code does not know, are left as they are.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gp_core::error::Error;
use serde_json::{Map, Value};
use tracing::warn;

/// What is recorded about one started program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PidRecord {
    pub pid: u32,
    /// The program's file name, as recorded (`Server.exe`).
    pub exe: String,
    /// When it was recorded, in milliseconds since the epoch.
    pub at: u64,
    /// The process start time, when it was recorded. Used to tell a reused process id from the original.
    pub start: Option<u64>,
}

/// The registry of started programs. Writers are serialised so two changes cannot interleave their
/// read-modify-write.
pub struct PidRegistry {
    path: PathBuf,
    write_lock: Mutex<()>,
}

impl PidRegistry {
    /// A registry backed by the file at `path`. The file is created on the first change.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            write_lock: Mutex::new(()),
        }
    }

    /// Records that `name` is running as `pid`, started from `exe` (a path; only its file name is kept).
    /// A write that fails is logged, not returned, as the Node side does; use [`PidRegistry::try_record`] to
    /// see the error.
    pub fn record(&self, name: &str, pid: u32, exe: &str, start: Option<u64>) {
        if let Err(err) = self.try_record(name, pid, exe, start) {
            warn!(server = name, error = %err, "could not record the server's process id");
        }
    }

    /// The same as [`PidRegistry::record`], returning the error when the file cannot be written.
    pub fn try_record(
        &self,
        name: &str,
        pid: u32,
        exe: &str,
        start: Option<u64>,
    ) -> Result<(), Error> {
        let _guard = crate::store::lock(&self.write_lock);
        let mut all = self.read_map();
        let mut entry = Map::new();
        entry.insert("pid".into(), Value::from(pid));
        entry.insert("exe".into(), Value::from(basename_of(exe)));
        entry.insert("at".into(), Value::from(crate::now_ms()));
        // Only written when known, so a file that Node reads never sees a null here.
        if let Some(start) = start {
            entry.insert("start".into(), Value::from(start));
        }
        all.insert(name.to_string(), Value::Object(entry));
        self.write_map(all)
    }

    /// Forgets `name`. Nothing is written when there was no record, so a stop of a server that was never
    /// started by the panel does not create the file.
    pub fn forget(&self, name: &str) {
        if let Err(err) = self.try_forget(name) {
            warn!(server = name, error = %err, "could not forget the server's process id");
        }
    }

    /// The same as [`PidRegistry::forget`], returning the error when the file cannot be written.
    pub fn try_forget(&self, name: &str) -> Result<(), Error> {
        let _guard = crate::store::lock(&self.write_lock);
        let mut all = self.read_map();
        if all.remove(name).is_none() {
            return Ok(());
        }
        self.write_map(all)
    }

    /// The record for `name`, if there is a readable one.
    pub fn get(&self, name: &str) -> Option<PidRecord> {
        let all = self.read_map();
        parse_record(all.get(name)?)
    }

    /// The process id of `name`, if that process is still running and still the program that was started.
    ///
    /// The program's name must match the recorded one (see [`same_image`]). When a start time was recorded,
    /// it must also match, which catches an id that the system has handed to a different program with the
    /// same name.
    pub fn live_pid(&self, name: &str) -> Option<u32> {
        let record = self.get(name)?;
        let info = gp_platform::process(record.pid)?;
        if !same_image(&info.name, &record.exe) {
            return None;
        }
        match record.start {
            Some(start) if start != info.start_time => None,
            _ => Some(record.pid),
        }
    }

    /// The file as a JSON object. A missing, damaged or non-object file reads as empty, the same as the Node
    /// `readJson` fallback. A damaged file is then overwritten by the next change, as Node does.
    fn read_map(&self) -> Map<String, Value> {
        match gp_store::atomic::read_json(&self.path) {
            Ok(Some(Value::Object(map))) => map,
            _ => Map::new(),
        }
    }

    fn write_map(&self, all: Map<String, Value>) -> Result<(), Error> {
        gp_store::atomic::write_json_atomic(&self.path, &Value::Object(all))
    }
}

/// The file name of a path, or an empty string when there is none.
fn basename_of(exe: &str) -> String {
    Path::new(exe)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn parse_record(value: &Value) -> Option<PidRecord> {
    let object = value.as_object()?;
    let pid = u32::try_from(object.get("pid")?.as_u64()?).ok()?;
    Some(PidRecord {
        pid,
        exe: object
            .get("exe")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        at: object.get("at").and_then(Value::as_u64).unwrap_or(0),
        start: object.get("start").and_then(Value::as_u64),
    })
}

/// Is `listed` (an image name, as the system lists it) the program called `wanted`?
///
/// Case does not matter. A name cut to 25 characters also counts, because some Windows builds cut long
/// names that way. A long recorded name (over 25 characters) therefore matches a listing of its first 25
/// characters. An empty listing never matches. This is the port of `sameImage` in `processCheck.js`.
pub fn same_image(listed: &str, wanted: &str) -> bool {
    let a = listed.trim().to_lowercase();
    let b = wanted.trim().to_lowercase();
    if a.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    b.chars().count() > 25 && a == b.chars().take(25).collect::<String>()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::fs;

    fn registry(dir: &Path) -> (PidRegistry, PathBuf) {
        let path = dir.join("state").join("server-pids.json");
        (PidRegistry::new(path.clone()), path)
    }

    #[test]
    fn same_image_ignores_case_and_handles_the_25_character_cut() {
        assert!(same_image("Server.exe", "server.EXE"));
        assert!(same_image("  Server.exe ", "Server.exe"));
        assert!(!same_image("", ""));
        assert!(!same_image("", "x.exe"));
        assert!(!same_image("Server.exe", "Other.exe"));

        let long = "RSDragonwildsServer-Win64-Shipping.exe";
        assert!(same_image(long, long));
        // The system cut the listed name to 25 characters.
        assert!(same_image(&long[..25], long));
        assert!(same_image(&long[..25].to_uppercase(), long));
        // A cut name is only the same program when it is exactly the cut.
        assert!(!same_image(&long[..24], long));
        // A short wanted name is never cut: a 25-character listing of it is a different name.
        assert!(!same_image(
            "abcdefghijklmnopqrstuvwxy",
            "abcdefghijklmnopqrstuvwx"
        ));
    }

    #[test]
    fn record_get_forget_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let (reg, path) = registry(dir.path());
        assert!(reg.get("alpha").is_none());

        reg.try_record("alpha", 4242, r"C:\Games\Server.exe", Some(99))
            .unwrap();
        let got = reg.get("alpha").expect("recorded");
        assert_eq!(got.pid, 4242);
        assert_eq!(got.exe, "Server.exe", "only the file name is kept");
        assert_eq!(got.start, Some(99));
        assert!(got.at > 0);

        // Without a start time nothing extra is written.
        reg.try_record("beta", 7, "beta.exe", None).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let stored: Value = serde_json::from_str(&text).unwrap();
        assert!(stored["beta"].get("start").is_none());
        assert_eq!(reg.get("beta").expect("beta").start, None);

        reg.try_forget("alpha").unwrap();
        assert!(reg.get("alpha").is_none());
        assert!(reg.get("beta").is_some());
    }

    #[test]
    fn forgetting_an_unknown_server_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (reg, path) = registry(dir.path());
        reg.try_forget("ghost").unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn reads_the_node_written_shape() {
        let dir = tempfile::tempdir().unwrap();
        let (reg, path) = registry(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"web": {"pid": 1234, "exe": "Server.exe", "at": 1700000000000}}"#,
        )
        .unwrap();
        let got = reg.get("web").expect("node record");
        assert_eq!(got.pid, 1234);
        assert_eq!(got.exe, "Server.exe");
        assert_eq!(got.at, 1_700_000_000_000);
        assert_eq!(got.start, None);
    }

    #[test]
    fn changes_keep_other_servers_and_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let (reg, path) = registry(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"web": {"pid": 1234, "exe": "Server.exe", "at": 5, "note": "from node"}}"#,
        )
        .unwrap();

        reg.try_record("other", 9, "other.exe", Some(1)).unwrap();
        let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(stored["web"]["note"], "from node");
        assert_eq!(stored["web"]["at"], 5);

        reg.try_forget("web").unwrap();
        let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(stored.get("web").is_none());
        assert_eq!(stored["other"]["pid"], 9);
    }

    #[test]
    fn a_damaged_file_reads_as_empty_and_is_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let (reg, path) = registry(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{ broken").unwrap();
        assert!(reg.get("anything").is_none());

        reg.try_record("fresh", 3, "fresh.exe", None).unwrap();
        assert_eq!(reg.get("fresh").expect("fresh").pid, 3);
    }

    #[test]
    fn concurrent_records_all_land() {
        let dir = tempfile::tempdir().unwrap();
        let (reg, _path) = registry(dir.path());
        std::thread::scope(|scope| {
            for i in 0..8u32 {
                let reg = &reg;
                scope.spawn(move || {
                    reg.try_record(&format!("server-{i}"), i + 1, "a.exe", None)
                        .unwrap();
                });
            }
        });
        for i in 0..8u32 {
            assert_eq!(reg.get(&format!("server-{i}")).expect("present").pid, i + 1);
        }
    }

    #[test]
    fn live_pid_finds_this_process_and_rejects_wrong_names_and_starts() {
        let dir = tempfile::tempdir().unwrap();
        let (reg, _path) = registry(dir.path());
        let me = gp_platform::process(std::process::id()).expect("this process is listed");

        reg.try_record("me", me.pid, &me.name, Some(me.start_time))
            .unwrap();
        assert_eq!(reg.live_pid("me"), Some(me.pid));

        // The same id recorded under another program name is not this program any more.
        reg.try_record("wrong-name", me.pid, "definitely-not-this.exe", None)
            .unwrap();
        assert_eq!(reg.live_pid("wrong-name"), None);

        // The same name with a different start time is a reused id.
        reg.try_record(
            "wrong-start",
            me.pid,
            &me.name,
            Some(me.start_time.wrapping_add(1)),
        )
        .unwrap();
        assert_eq!(reg.live_pid("wrong-start"), None);

        assert_eq!(reg.live_pid("never-recorded"), None);
    }

    #[test]
    fn live_pid_is_none_for_a_process_that_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (reg, _path) = registry(dir.path());
        // A process id the system will not have handed out; the check must report it as not running.
        reg.try_record("gone", u32::MAX, "Server.exe", None)
            .unwrap();
        assert_eq!(reg.live_pid("gone"), None);
    }
}
