//! The server list, read from `<data>/servers.json`.
//!
//! The file is written by the Node app and, during the handover, by the Rust daemon too. Every read looks at
//! the file's size and modification time first, so a change made by either side shows up on the next call
//! without a restart. Reading is cheap: a `stat` per call, and a parse only when the file has changed.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use serde::Deserialize;
use tracing::warn;

use crate::entry::ServerEntry;

/// The file's identity at one moment: a change in either field means it must be read again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

/// The stamp of a file, or `None` when it is missing or cannot be inspected.
pub(crate) fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

/// Locks a mutex, recovering the data if another thread panicked while holding it. The data here is plain
/// state that is re-read from disk anyway, so a poisoned lock is not a reason to stop.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The shape of `servers.json`. Only the list is needed here.
#[derive(Deserialize)]
struct StoreFile {
    servers: Vec<ServerEntry>,
}

#[derive(Default)]
struct State {
    /// The file as it was when `list` was read. `None` when nothing has been read yet.
    stamp: Option<FileStamp>,
    list: Arc<Vec<ServerEntry>>,
}

/// The server list, kept in step with `servers.json`.
pub struct ServerStore {
    path: PathBuf,
    state: Mutex<State>,
}

impl ServerStore {
    /// A store for the file at `path`. Nothing is read until the first call to [`ServerStore::all`].
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            state: Mutex::new(State::default()),
        }
    }

    /// Every server. The same `Arc` is returned until the file changes, so callers can hold it cheaply.
    ///
    /// A missing file, or one that cannot be parsed, keeps the last list that was read (empty at first). A
    /// half-written or hand-edited file therefore never makes the servers disappear from the panel.
    pub fn all(&self) -> Arc<Vec<ServerEntry>> {
        let mut state = lock(&self.state);
        let now = file_stamp(&self.path);
        // Missing file: keep what we have. The stamp is left alone so that a file that comes back is read.
        let Some(now) = now else {
            return Arc::clone(&state.list);
        };
        if state.stamp.as_ref() == Some(&now) {
            return Arc::clone(&state.list);
        }
        match fs::read_to_string(&self.path) {
            Ok(text) => match serde_json::from_str::<StoreFile>(&text) {
                Ok(file) => state.list = Arc::new(file.servers),
                Err(err) => warn!(
                    path = %self.path.display(),
                    error = %err,
                    "servers.json cannot be parsed; keeping the last good server list"
                ),
            },
            // Not readable right now (a moment's lock, say). Leave the stamp so the next call tries again.
            Err(_) => return Arc::clone(&state.list),
        }
        // Parsed or not, this version of the file has been looked at; do not retry it until it changes.
        state.stamp = Some(now);
        Arc::clone(&state.list)
    }

    /// The server with this name, if there is one.
    pub fn get(&self, name: &str) -> Option<ServerEntry> {
        self.all()
            .iter()
            .find(|server| server.name == name)
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn write(path: &Path, text: &str) {
        fs::write(path, text).expect("write test file");
    }

    fn names(store: &ServerStore) -> Vec<String> {
        store.all().iter().map(|s| s.name.clone()).collect()
    }

    #[test]
    fn a_missing_file_is_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let store = ServerStore::new(dir.path().join("servers.json"));
        assert!(store.all().is_empty());
        assert!(store.get("anything").is_none());
    }

    #[test]
    fn reads_the_node_written_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        write(
            &path,
            r#"{"schemaVersion": 1, "servers": [
                {"id": "a", "name": "Alpha", "type": "minecraft", "port": 25565, "processName": "java.exe"},
                {"name": "Beta", "type": "valheim", "queryPort": "2457", "method": "gamedig"}
            ]}"#,
        );
        let store = ServerStore::new(path);
        assert_eq!(names(&store), vec!["Alpha", "Beta"]);
        let alpha = store.get("Alpha").expect("alpha");
        assert_eq!(alpha.kind, "minecraft");
        assert_eq!(alpha.port, Some(25565));
        assert_eq!(store.get("Beta").expect("beta").query_port, Some(2457));
        assert!(store.get("Gamma").is_none());
    }

    #[test]
    fn reloads_when_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        write(&path, r#"{"servers": [{"name": "One"}]}"#);
        let store = ServerStore::new(path.clone());
        assert_eq!(names(&store), vec!["One"]);

        // A different length, so the change shows even on a coarse modification clock.
        write(
            &path,
            r#"{"servers": [{"name": "One"}, {"name": "Two-longer"}]}"#,
        );
        assert_eq!(names(&store), vec!["One", "Two-longer"]);
    }

    #[test]
    fn unchanged_file_returns_the_same_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        write(&path, r#"{"servers": [{"name": "One"}]}"#);
        let store = ServerStore::new(path);
        let first = store.all();
        let second = store.all();
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn a_corrupt_file_keeps_the_last_good_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        write(&path, r#"{"servers": [{"name": "Keep"}]}"#);
        let store = ServerStore::new(path.clone());
        assert_eq!(names(&store), vec!["Keep"]);

        write(&path, r#"{"servers": [{"name": "Half"#);
        assert_eq!(
            names(&store),
            vec!["Keep"],
            "a damaged file must not empty the list"
        );

        // Fixed again: the new content is picked up.
        write(&path, r#"{"servers": []}"#);
        assert!(names(&store).is_empty());
    }

    #[test]
    fn a_corrupt_file_at_first_is_an_empty_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        write(&path, "not json at all");
        let store = ServerStore::new(path);
        assert!(store.all().is_empty());
    }

    #[test]
    fn a_deleted_file_keeps_the_last_good_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("servers.json");
        write(&path, r#"{"servers": [{"name": "Still"}]}"#);
        let store = ServerStore::new(path.clone());
        assert_eq!(names(&store), vec!["Still"]);
        fs::remove_file(&path).unwrap();
        assert_eq!(names(&store), vec!["Still"]);
    }
}
