//! Whether each server is meant to be running, in `<data>/state/server-intent.json`.
//!
//! The file has the shape `serverIntent.js` writes: `{ "<server name>": { "desired": "running" | "stopped", "at": ms } }`.
//! It is what tells a crash (meant to be running, is not) from a deliberate stop (meant to be stopped). The file
//! is kept in memory and reloaded when its size or modification time changes, because the Node side may write
//! it during the handover. Changes are written as one key at a time, so keys this code does not know are kept.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gp_core::error::Error;
use serde_json::{Map, Value};
use tracing::warn;

use crate::store::{file_stamp, lock, FileStamp};

/// What a server is meant to be doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Desired {
    Running,
    Stopped,
}

impl Desired {
    fn as_str(self) -> &'static str {
        match self {
            Desired::Running => "running",
            Desired::Stopped => "stopped",
        }
    }

    /// Reads the stored word. Any other word means "no intent", as the Node side treats it.
    fn parse(word: &str) -> Option<Self> {
        match word {
            "running" => Some(Desired::Running),
            "stopped" => Some(Desired::Stopped),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Cache {
    /// The file as it was when `map` was read.
    stamp: Option<FileStamp>,
    map: Map<String, Value>,
}

/// The recorded intent of every server.
pub struct IntentStore {
    path: PathBuf,
    cache: Mutex<Cache>,
}

impl IntentStore {
    /// A store backed by the file at `path`. The file is read on first use.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            cache: Mutex::new(Cache::default()),
        }
    }

    /// The desired state of `name`, or `None` when none is recorded.
    pub fn get(&self, name: &str) -> Option<Desired> {
        let mut cache = lock(&self.cache);
        self.refresh(&mut cache);
        desired_in(&cache.map, name)
    }

    /// When the desired state of `name` was last set, in milliseconds since the epoch.
    pub fn since(&self, name: &str) -> Option<u64> {
        let mut cache = lock(&self.cache);
        self.refresh(&mut cache);
        cache.map.get(name)?.get("at")?.as_u64()
    }

    /// Records the desired state of `name`. A write that fails is logged, not returned, as the Node side does;
    /// use [`IntentStore::try_set`] to see the error.
    pub fn set(&self, name: &str, desired: Desired) {
        if let Err(err) = self.try_set(name, desired) {
            warn!(server = name, error = %err, "could not record the server's intent");
        }
    }

    /// The same as [`IntentStore::set`], returning the error when the file cannot be written. Nothing is written
    /// when the name already holds that value, so the "since" time stays put.
    pub fn try_set(&self, name: &str, desired: Desired) -> Result<(), Error> {
        let mut cache = lock(&self.cache);
        self.refresh(&mut cache);
        if desired_in(&cache.map, name) == Some(desired) {
            return Ok(());
        }
        let mut entry = Map::new();
        entry.insert("desired".into(), Value::from(desired.as_str()));
        entry.insert("at".into(), Value::from(crate::now_ms()));
        cache.map.insert(name.to_string(), Value::Object(entry));
        self.persist(&mut cache)
    }

    /// Forgets `name`. A failed write is logged, not returned; see [`IntentStore::try_forget`].
    pub fn forget(&self, name: &str) {
        if let Err(err) = self.try_forget(name) {
            warn!(server = name, error = %err, "could not forget the server's intent");
        }
    }

    /// The same as [`IntentStore::forget`], returning the error. Nothing is written when there was no record.
    pub fn try_forget(&self, name: &str) -> Result<(), Error> {
        let mut cache = lock(&self.cache);
        self.refresh(&mut cache);
        if cache.map.remove(name).is_none() {
            return Ok(());
        }
        self.persist(&mut cache)
    }

    /// Reloads the file if it has changed since it was read. A missing or damaged file reads as empty, as in
    /// the Node `readJson` fallback.
    fn refresh(&self, cache: &mut Cache) {
        let now = file_stamp(&self.path);
        if now == cache.stamp {
            return;
        }
        cache.map = read_map(&self.path);
        cache.stamp = now;
    }

    fn persist(&self, cache: &mut Cache) -> Result<(), Error> {
        match gp_store::atomic::write_json_atomic(&self.path, &Value::Object(cache.map.clone())) {
            Ok(()) => {
                cache.stamp = file_stamp(&self.path);
                Ok(())
            }
            Err(err) => {
                // The file on disk may not match memory now. Clearing the stamp makes the next call reload it.
                cache.stamp = None;
                Err(err)
            }
        }
    }
}

fn desired_in(map: &Map<String, Value>, name: &str) -> Option<Desired> {
    map.get(name)?
        .get("desired")?
        .as_str()
        .and_then(Desired::parse)
}

fn read_map(path: &Path) -> Map<String, Value> {
    match gp_store::atomic::read_json(path) {
        Ok(Some(Value::Object(map))) => map,
        _ => Map::new(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::fs;

    fn store(dir: &Path) -> (IntentStore, PathBuf) {
        let path = dir.join("state").join("server-intent.json");
        (IntentStore::new(path.clone()), path)
    }

    #[test]
    fn set_get_since_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let (intent, path) = store(dir.path());
        assert_eq!(intent.get("alpha"), None);
        assert_eq!(intent.since("alpha"), None);

        intent.try_set("alpha", Desired::Running).unwrap();
        assert_eq!(intent.get("alpha"), Some(Desired::Running));
        assert!(intent.since("alpha").unwrap() > 0);

        intent.try_set("alpha", Desired::Stopped).unwrap();
        assert_eq!(intent.get("alpha"), Some(Desired::Stopped));

        // A fresh store reads what was written.
        let again = IntentStore::new(path);
        assert_eq!(again.get("alpha"), Some(Desired::Stopped));
    }

    #[test]
    fn setting_the_same_value_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (intent, path) = store(dir.path());
        intent.try_set("alpha", Desired::Running).unwrap();

        // Replace the stored time with a marker. A write from set() would replace it again.
        fs::write(&path, r#"{"alpha": {"desired": "running", "at": 5}}"#).unwrap();
        intent.try_set("alpha", Desired::Running).unwrap();
        assert_eq!(intent.since("alpha"), Some(5));
    }

    #[test]
    fn reads_the_node_written_shape() {
        let dir = tempfile::tempdir().unwrap();
        let (intent, path) = store(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"alpha": {"desired": "stopped", "at": 1700000000000}}"#,
        )
        .unwrap();
        assert_eq!(intent.get("alpha"), Some(Desired::Stopped));
        assert_eq!(intent.since("alpha"), Some(1_700_000_000_000));
    }

    #[test]
    fn an_unknown_desired_word_means_no_intent() {
        let dir = tempfile::tempdir().unwrap();
        let (intent, path) = store(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, r#"{"alpha": {"desired": "maybe", "at": 1}}"#).unwrap();
        assert_eq!(intent.get("alpha"), None);
    }

    #[test]
    fn reloads_when_another_writer_changes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let (intent, path) = store(dir.path());
        intent.try_set("alpha", Desired::Running).unwrap();
        assert_eq!(intent.get("alpha"), Some(Desired::Running));

        // Another writer (the Node app) records a stop. The length differs, so the change is seen at once.
        fs::write(
            &path,
            r#"{"alpha": {"desired": "stopped", "at": 1234567890123}}"#,
        )
        .unwrap();
        assert_eq!(intent.get("alpha"), Some(Desired::Stopped));
        assert_eq!(intent.since("alpha"), Some(1_234_567_890_123));
    }

    #[test]
    fn unknown_keys_and_servers_are_kept_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let (intent, path) = store(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"beta": {"desired": "running", "at": 7, "note": "kept"}}"#,
        )
        .unwrap();

        intent.try_set("alpha", Desired::Running).unwrap();
        let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(stored["beta"]["note"], "kept");
        assert_eq!(stored["alpha"]["desired"], "running");

        intent.try_forget("beta").unwrap();
        let stored: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(stored.get("beta").is_none());
        assert_eq!(stored["alpha"]["desired"], "running");
    }

    #[test]
    fn forget_removes_and_unknown_forget_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (intent, path) = store(dir.path());
        intent.try_forget("ghost").unwrap();
        assert!(!path.exists());

        intent.try_set("alpha", Desired::Running).unwrap();
        intent.try_forget("alpha").unwrap();
        assert_eq!(intent.get("alpha"), None);
    }

    #[test]
    fn a_damaged_file_reads_as_empty_and_is_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let (intent, path) = store(dir.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "[[ not json").unwrap();
        assert_eq!(intent.get("alpha"), None);

        intent.try_set("alpha", Desired::Stopped).unwrap();
        assert_eq!(intent.get("alpha"), Some(Desired::Stopped));
    }

    #[test]
    fn a_missing_file_is_no_intent() {
        let dir = tempfile::tempdir().unwrap();
        let (intent, _path) = store(dir.path());
        assert_eq!(intent.get("alpha"), None);
        assert_eq!(intent.since("alpha"), None);
    }
}
