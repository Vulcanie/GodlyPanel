//! Whether a server is running, and whether it has really stopped (port of `services/serverState.js`), and the process listing
//! that every poll cycle shares (`listByNameShared` in `services/serverProcesses.js`).
//!
//! The rules are Node's. A server's own program is one that runs from inside one of its folders. A lookup that failed is
//! "unknown": when asking whether a server is running, unknown counts as running; when asking whether it has stopped, unknown
//! never counts as stopped. A server the panel started is also running while its recorded process id is alive.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use gp_platform::ProcInfo;
use tokio::sync::Mutex;

use crate::control::Engine;
use crate::entry::ServerEntry;
use crate::ownership::{find_in, keep_port, Found};
use crate::poll;

/// How long one process listing answers every question asked in the meantime. Node uses 1.5 s; the poller asks for 2 s.
pub const SNAPSHOT_TTL: Duration = Duration::from_secs(2);

/// Node's `SHARED_PROGRAM`: the Java launcher, which every Minecraft server runs under, so its name says nothing about which
/// server is running.
pub fn is_shared_program(process_name: &str) -> bool {
    matches!(
        process_name.to_ascii_lowercase().as_str(),
        "java" | "javaw" | "java.exe" | "javaw.exe"
    )
}

/// One process listing, shared by every question asked within its time to live. A listing that could not be taken is kept as
/// `None` ("unknown"). An empty listing is treated the same way: a PC always runs some program, so an empty one means the
/// listing failed (`gp_platform::list_processes` answers an empty list when the system would not say).
pub struct ProcessSnapshot {
    ttl: Duration,
    taken: Mutex<Option<Taken>>,
}

struct Taken {
    at: Instant,
    processes: Option<Arc<Vec<ProcInfo>>>,
}

impl Default for ProcessSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessSnapshot {
    /// A snapshot that shares each listing for [`SNAPSHOT_TTL`].
    pub fn new() -> ProcessSnapshot {
        ProcessSnapshot::with_ttl(SNAPSHOT_TTL)
    }

    /// A snapshot that shares each listing for `ttl` (zero means every question takes a new listing).
    pub fn with_ttl(ttl: Duration) -> ProcessSnapshot {
        ProcessSnapshot {
            ttl,
            taken: Mutex::new(None),
        }
    }

    /// Every running program, or `None` when the listing could not be taken. A question asked while a listing is being taken
    /// waits for that one rather than starting another.
    pub async fn listing(&self) -> Option<Arc<Vec<ProcInfo>>> {
        let mut taken = self.taken.lock().await;
        if let Some(fresh) = taken.as_ref().filter(|t| t.at.elapsed() < self.ttl) {
            return fresh.processes.clone();
        }
        let processes = take_listing().await;
        *taken = Some(Taken {
            at: Instant::now(),
            processes: processes.clone(),
        });
        processes
    }

    /// The running programs with this image name, split into the server's own (inside `roots`) and foreign ones. Unknown when
    /// the listing could not be taken.
    pub async fn find(&self, process_name: &str, roots: &[String]) -> Found {
        match self.listing().await {
            Some(all) => find_in(process_name, roots, all.as_slice()),
            None => Found {
                unknown: true,
                ..Found::default()
            },
        }
    }
}

async fn take_listing() -> Option<Arc<Vec<ProcInfo>>> {
    let processes = tokio::task::spawn_blocking(gp_platform::list_processes)
        .await
        .ok()?;
    (!processes.is_empty()).then(|| Arc::new(processes))
}

static SHARED: OnceLock<ProcessSnapshot> = OnceLock::new();

/// The one listing the poller and `is_program_alive(.., shared: true)` share, as Node's `listByNameShared` is shared.
pub fn shared_snapshot() -> &'static ProcessSnapshot {
    SHARED.get_or_init(ProcessSnapshot::new)
}

/// The folders the server's own program may run from, as the ownership check wants them.
pub(crate) fn roots_of(entry: &ServerEntry) -> Vec<String> {
    entry
        .roots()
        .iter()
        .map(|r| r.to_string_lossy().into_owned())
        .collect()
}

/// The image name the server's own program is looked up by, when that name tells the server apart: set, and not a name that
/// many servers share.
fn telling_name(entry: &ServerEntry) -> Option<&str> {
    entry
        .process_name
        .as_deref()
        .filter(|name| !name.is_empty() && !is_shared_program(name))
}

/// The server's own programs, from `snapshot` when one is given (a poll cycle), else from a fresh lookup of its own.
async fn found_for(
    engine: &Engine,
    entry: &ServerEntry,
    snapshot: Option<&ProcessSnapshot>,
) -> Found {
    match (snapshot, entry.process_name.as_deref()) {
        (Some(shared), Some(name)) => keep_port(shared.find(name, &roots_of(entry)).await, entry),
        _ => engine.find_processes(entry).await,
    }
}

/// Is the server's own program running? `Some(true)` or `Some(false)` when its image name says so, and `None` when it cannot be
/// told: the entry has no process name, the name is one many servers share (Minecraft's `java`), or the lookup failed.
///
/// `shared` answers from the listing every server in one poll cycle shares, rather than from a lookup of its own.
pub async fn is_program_alive(engine: &Engine, entry: &ServerEntry, shared: bool) -> Option<bool> {
    telling_name(entry)?;
    let snapshot = shared.then(shared_snapshot);
    let found = found_for(engine, entry, snapshot).await;
    (!found.unknown).then_some(!found.owned.is_empty())
}

/// Is this server running right now? Used before anything that must not happen to a live server: changing its ports, or deleting
/// it.
///
/// `last_seen_online` is the poller's last reading for the server (Node reads it from `serverStatus`). A `process` server that
/// reads as online is checked again, since its own program has to be there; an unknown lookup counts as running. Whatever the
/// reading says, a server whose recorded process id is still alive is running.
pub async fn is_server_running(
    engine: &Engine,
    entry: &ServerEntry,
    last_seen_online: bool,
) -> bool {
    let mut running = last_seen_online;
    if running && entry.method.as_deref() == Some("process") {
        running = engine.find_processes(entry).await.owned_running();
    }
    running || engine.pids.live_pid(&entry.name).is_some()
}

/// Is there anything that a new start would duplicate? Looks for the server's program itself, whatever the last status said: a
/// status reads offline while a game is still loading, while its RCON is shut, before the first poll and when a poll could not
/// list what is running. A lookup that fails here counts as running.
pub async fn has_program(engine: &Engine, entry: &ServerEntry) -> bool {
    engine.find_processes(entry).await.owned_running()
        || engine.pids.live_pid(&entry.name).is_some()
}

/// Has this server really finished stopping? Stricter than "not running": it is for waiting on a stop before files are copied or
/// the server is started again, where a game still writing its save is as bad as one still up.
///
/// A server the panel started and still has a live process id for has not stopped. A server with a usable process name is judged
/// by its own program (a failed lookup is not "gone"). Any other server is judged by a fresh poll of it.
pub async fn is_fully_stopped(engine: &Engine, entry: &ServerEntry) -> bool {
    if engine.pids.live_pid(&entry.name).is_some() {
        return false;
    }
    if telling_name(entry).is_some() {
        return engine.find_processes(entry).await.owned_gone();
    }
    !poll::probe(engine, entry, shared_snapshot()).await.online
}

#[cfg(test)]
pub(crate) mod test_support {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use gp_core::paths::DataDirs;
    use gp_games::Profiles;
    use gp_platform::ProcInfo;
    use serde_json::Value;

    use crate::control::Engine;
    use crate::entry::ServerEntry;
    use crate::ops::Ops;

    /// An engine whose data folder is `<root>/data`, with the real runtime profiles.
    pub fn engine_in(root: &Path) -> Engine {
        let dirs = DataDirs::new(root.join("data"), root.join("secrets"), None);
        let profiles = Profiles::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../games/runtime/profiles.toml"),
        )
        .unwrap();
        Engine::new(&dirs, Arc::new(profiles), Ops::new(None))
    }

    /// Writes `servers.json` the way the Node app does: `{ "servers": [...] }`.
    pub fn write_servers(root: &Path, servers: Value) {
        let path = root.join("data").join("servers.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::json!({ "servers": servers }).to_string()).unwrap();
    }

    /// This test binary's own program: always running, from a folder the test knows.
    pub fn own_program() -> ProcInfo {
        gp_platform::process(std::process::id()).expect("this process is listed")
    }

    /// The folder the own program runs from.
    pub fn own_folder() -> PathBuf {
        own_program()
            .exe
            .expect("the test binary has a path")
            .parent()
            .expect("it has a folder")
            .to_path_buf()
    }

    pub fn entry(value: Value) -> ServerEntry {
        serde_json::from_value(value).unwrap()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::test_support::{engine_in, entry, own_folder, own_program};
    use super::*;
    use serde_json::json;

    const ABSENT: &str = "gp-definitely-not-running-xyz.exe";

    #[test]
    fn the_shared_java_launcher_is_recognised_in_its_forms() {
        assert!(is_shared_program("java.exe"));
        assert!(is_shared_program("JavaW"));
        assert!(is_shared_program("javaw.exe"));
        assert!(!is_shared_program("javaser.exe"));
        assert!(!is_shared_program("java.exe.bak"));
        assert!(!is_shared_program(""));
    }

    #[tokio::test]
    async fn one_listing_answers_every_question_within_its_time() {
        let snapshot = ProcessSnapshot::with_ttl(Duration::from_secs(3600));
        let first = snapshot.listing().await.expect("a listing");
        let second = snapshot.listing().await.expect("a listing");
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[tokio::test]
    async fn a_zero_time_to_live_takes_a_new_listing_each_time() {
        let snapshot = ProcessSnapshot::with_ttl(Duration::ZERO);
        let first = snapshot.listing().await.expect("a listing");
        let second = snapshot.listing().await.expect("a listing");
        assert!(!Arc::ptr_eq(&first, &second));
    }

    #[tokio::test]
    async fn the_snapshot_splits_own_programs_from_foreign_ones() {
        let me = own_program();
        let snapshot = ProcessSnapshot::new();

        let own = snapshot
            .find(&me.name, &[own_folder().to_string_lossy().into_owned()])
            .await;
        assert!(own.owned.iter().any(|p| p.pid == me.pid));
        assert!(!own.unknown);

        let elsewhere = std::env::temp_dir().join("gp-state-test-elsewhere");
        let foreign = snapshot
            .find(&me.name, &[elsewhere.to_string_lossy().into_owned()])
            .await;
        assert!(foreign.owned.is_empty());
        assert!(foreign.foreign.iter().any(|p| p.pid == me.pid));
    }

    #[tokio::test]
    async fn a_program_alive_answer_needs_a_name_that_tells_servers_apart() {
        let root = tempfile::tempdir().unwrap();
        let engine = engine_in(root.path());
        let nameless = entry(json!({ "name": "A", "type": "conan" }));
        assert_eq!(is_program_alive(&engine, &nameless, false).await, None);
        let java = entry(json!({ "name": "B", "type": "minecraft", "processName": "java.exe" }));
        assert_eq!(is_program_alive(&engine, &java, false).await, None);
        let shared = entry(json!({ "name": "B", "type": "minecraft", "processName": "javaw" }));
        assert_eq!(is_program_alive(&engine, &shared, true).await, None);
    }

    #[tokio::test]
    async fn a_program_alive_answer_says_whether_the_servers_own_program_runs() {
        let root = tempfile::tempdir().unwrap();
        let engine = engine_in(root.path());
        let me = own_program();
        let mine = entry(json!({
            "name": "Mine", "type": "conan", "processName": me.name,
            "installDir": own_folder().to_string_lossy(),
        }));
        assert_eq!(is_program_alive(&engine, &mine, false).await, Some(true));
        assert_eq!(is_program_alive(&engine, &mine, true).await, Some(true));

        let absent = entry(json!({
            "name": "Absent", "type": "conan", "processName": ABSENT,
            "installDir": own_folder().to_string_lossy(),
        }));
        assert_eq!(is_program_alive(&engine, &absent, false).await, Some(false));
        assert_eq!(is_program_alive(&engine, &absent, true).await, Some(false));

        // The same name, but the folder is somewhere else: another server's program, not this one.
        let elsewhere = entry(json!({
            "name": "Else", "type": "conan", "processName": me.name,
            "installDir": std::env::temp_dir().join("gp-state-test-else").to_string_lossy(),
        }));
        assert_eq!(
            is_program_alive(&engine, &elsewhere, false).await,
            Some(false)
        );
    }

    #[tokio::test]
    async fn a_running_server_is_recognised_by_its_program_or_its_recorded_pid() {
        let root = tempfile::tempdir().unwrap();
        let engine = engine_in(root.path());
        let me = own_program();
        let mine = entry(json!({
            "name": "Mine", "type": "conan", "method": "process", "processName": me.name,
            "installDir": own_folder().to_string_lossy(),
        }));
        assert!(is_server_running(&engine, &mine, true).await);
        assert!(
            !is_server_running(&engine, &mine, false).await,
            "no reading says online, and no pid is recorded"
        );

        // A process reading that says online is checked again: here its program is not there.
        let gone = entry(json!({
            "name": "Gone", "type": "conan", "method": "process", "processName": ABSENT,
            "installDir": own_folder().to_string_lossy(),
        }));
        assert!(!is_server_running(&engine, &gone, true).await);

        // Not a process server: the reading is what counts.
        let rcon = entry(json!({ "name": "Rcon", "type": "conan", "method": "rcon" }));
        assert!(is_server_running(&engine, &rcon, true).await);

        // A recorded pid that is alive makes a server running whatever the reading says.
        let recorded = entry(json!({ "name": "Recorded", "type": "conan", "method": "rcon" }));
        engine
            .pids
            .try_record("Recorded", me.pid, &me.name, Some(me.start_time))
            .unwrap();
        assert!(is_server_running(&engine, &recorded, false).await);
    }

    #[tokio::test]
    async fn a_server_has_not_stopped_while_its_program_or_recorded_pid_is_there() {
        let root = tempfile::tempdir().unwrap();
        let engine = engine_in(root.path());
        let me = own_program();
        let mine = entry(json!({
            "name": "Mine", "type": "conan", "processName": me.name,
            "installDir": own_folder().to_string_lossy(),
        }));
        assert!(!is_fully_stopped(&engine, &mine).await);

        let absent = entry(json!({
            "name": "Absent", "type": "conan", "processName": ABSENT,
            "installDir": own_folder().to_string_lossy(),
        }));
        assert!(is_fully_stopped(&engine, &absent).await);

        let recorded = entry(json!({ "name": "Recorded", "type": "conan", "processName": ABSENT }));
        engine
            .pids
            .try_record("Recorded", me.pid, &me.name, Some(me.start_time))
            .unwrap();
        assert!(!is_fully_stopped(&engine, &recorded).await);
    }

    #[tokio::test]
    async fn a_server_without_a_telling_name_is_judged_by_a_fresh_poll() {
        let root = tempfile::tempdir().unwrap();
        let engine = engine_in(root.path());
        // No process name and no RCON port: the poll finds nothing, so it has stopped.
        let quiet = entry(json!({ "name": "Quiet", "type": "conan", "method": "rcon" }));
        assert!(is_fully_stopped(&engine, &quiet).await);
        // A Minecraft server's java is shared, so only its poll can say.
        let shared =
            entry(json!({ "name": "Shared", "type": "minecraft", "processName": "java.exe" }));
        assert!(is_fully_stopped(&engine, &shared).await);
    }
}
