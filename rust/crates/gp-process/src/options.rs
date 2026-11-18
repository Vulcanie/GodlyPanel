//! Per-server settings for the operations features, in `<data>/state/server-options.json` (port of
//! `data/serverOptions.js`).
//!
//! What to do when a server crashes, whether to start it with the panel, and what to back up. They are kept apart
//! from the server's own entry in `servers.json` so the two can change independently. The file is a map of server
//! name to options object. Only the keys this code knows are read; the rest of the file is left alone, because
//! the Node side writes it and is the only writer.
//!
//! This store is read-only. Node still owns the file, so a missing key or a damaged value simply reads as the
//! default, the same as the Node `merge`. The file is kept in memory and reloaded when its size or modification
//! time changes, as the other stores in this crate do.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Map, Value};

use crate::store::{file_stamp, lock, FileStamp};

/// The backup part of a server's options. A `None` field means "use the panel-wide setting".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupOptions {
    /// `None` means the game's usual save folders; otherwise the folders to copy.
    pub paths: Option<Vec<BackupPath>>,
    /// `"auto"` (stop the server for the copy unless the game can save on command), `"stop"` or `"live"`.
    pub mode: String,
    pub keep_count: Option<u64>,
    pub keep_days: Option<u64>,
    pub keep_daily: Option<u64>,
    pub keep_weekly: Option<u64>,
    pub keep_monthly: Option<u64>,
    pub keep_manual: Option<u64>,
    pub skip_unchanged: Option<bool>,
    /// Whether a game update backs up first.
    pub before_update: Option<bool>,
    pub format: Option<String>,
    pub level: Option<String>,
    /// The most this server's backups may take up on disk, in bytes. `None` means no limit.
    pub max_total_bytes: Option<u64>,
}

/// One folder to back up, as `{ path, label? }` in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupPath {
    pub path: String,
    pub label: Option<String>,
}

/// The options of one server, with every default applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerOptions {
    /// Restart the server if it dies while it is meant to be running. Off until asked for: a server someone
    /// closes by hand must not come back on its own.
    pub auto_restart: bool,
    /// Start it when the panel starts.
    pub auto_start: bool,
    /// Restart it when its program runs but it has stopped answering. Off by default: a server mid-save can look
    /// unresponsive for a while.
    pub restart_when_unresponsive: bool,
    /// How many minutes it may be unresponsive before the restart.
    pub unresponsive_minutes: u64,
    pub backup: BackupOptions,
}

impl Default for BackupOptions {
    fn default() -> Self {
        Self {
            paths: None,
            mode: "auto".to_string(),
            keep_count: None,
            keep_days: None,
            keep_daily: None,
            keep_weekly: None,
            keep_monthly: None,
            keep_manual: None,
            skip_unchanged: None,
            before_update: None,
            format: None,
            level: None,
            max_total_bytes: None,
        }
    }
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            auto_restart: false,
            auto_start: false,
            restart_when_unresponsive: false,
            unresponsive_minutes: 10,
            backup: BackupOptions::default(),
        }
    }
}

#[derive(Default)]
struct Cache {
    /// The file as it was when `map` was read.
    stamp: Option<FileStamp>,
    map: Map<String, Value>,
}

/// The options of every server, as the Node side last wrote them.
pub struct OptionsStore {
    path: PathBuf,
    cache: Mutex<Cache>,
}

impl OptionsStore {
    /// A store backed by the file at `path`. The file is read on first use.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            cache: Mutex::new(Cache::default()),
        }
    }

    /// The options of `name`. A missing file, a missing server or a missing key gives the default; nothing is
    /// written.
    pub fn get(&self, name: &str) -> ServerOptions {
        let mut cache = lock(&self.cache);
        self.refresh(&mut cache);
        parse_options(cache.map.get(name))
    }

    /// Reloads the file if it has changed since it was read. A missing or damaged file reads as empty.
    fn refresh(&self, cache: &mut Cache) {
        let now = file_stamp(&self.path);
        if now == cache.stamp {
            return;
        }
        cache.map = read_map(&self.path);
        cache.stamp = now;
    }
}

fn read_map(path: &Path) -> Map<String, Value> {
    match gp_store::atomic::read_json(path) {
        Ok(Some(Value::Object(map))) => map,
        _ => Map::new(),
    }
}

/// Applies the defaults to one server's stored object. Each key is taken only when it has the right type; anything
/// else gives the default, which keeps a hand-edited file from breaking the panel.
fn parse_options(stored: Option<&Value>) -> ServerOptions {
    let defaults = ServerOptions::default();
    let Some(own) = stored.and_then(Value::as_object) else {
        return defaults;
    };
    ServerOptions {
        auto_restart: flag(own, "autoRestart", defaults.auto_restart),
        auto_start: flag(own, "autoStart", defaults.auto_start),
        restart_when_unresponsive: flag(
            own,
            "restartWhenUnresponsive",
            defaults.restart_when_unresponsive,
        ),
        unresponsive_minutes: own
            .get("unresponsiveMinutes")
            .and_then(Value::as_u64)
            .unwrap_or(defaults.unresponsive_minutes),
        backup: parse_backup(own.get("backup")),
    }
}

/// The `backup` object, merged one level down over its defaults, as the Node `merge` does.
fn parse_backup(stored: Option<&Value>) -> BackupOptions {
    let defaults = BackupOptions::default();
    let Some(own) = stored.and_then(Value::as_object) else {
        return defaults;
    };
    BackupOptions {
        paths: own.get("paths").and_then(Value::as_array).map(|items| {
            items
                .iter()
                .filter_map(parse_backup_path)
                .collect::<Vec<_>>()
        }),
        mode: match own.get("mode").and_then(Value::as_str) {
            Some(mode @ ("auto" | "stop" | "live")) => mode.to_string(),
            _ => defaults.mode,
        },
        keep_count: count(own, "keepCount"),
        keep_days: count(own, "keepDays"),
        keep_daily: count(own, "keepDaily"),
        keep_weekly: count(own, "keepWeekly"),
        keep_monthly: count(own, "keepMonthly"),
        keep_manual: count(own, "keepManual"),
        skip_unchanged: own.get("skipUnchanged").and_then(Value::as_bool),
        before_update: own.get("beforeUpdate").and_then(Value::as_bool),
        format: own
            .get("format")
            .and_then(Value::as_str)
            .map(str::to_string),
        level: own.get("level").and_then(Value::as_str).map(str::to_string),
        max_total_bytes: count(own, "maxTotalBytes"),
    }
}

/// One `{ path, label? }` entry. An entry without a string path is dropped.
fn parse_backup_path(value: &Value) -> Option<BackupPath> {
    let object = value.as_object()?;
    Some(BackupPath {
        path: object.get("path")?.as_str()?.to_string(),
        label: object
            .get("label")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

fn flag(own: &Map<String, Value>, key: &str, default: bool) -> bool {
    own.get(key).and_then(Value::as_bool).unwrap_or(default)
}

/// A nullable count: `None` when the key is absent, `null` or not a non-negative whole number.
fn count(own: &Map<String, Value>, key: &str) -> Option<u64> {
    own.get(key).and_then(Value::as_u64)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::fs;

    fn store(dir: &Path) -> (OptionsStore, PathBuf) {
        let path = dir.join("state").join("server-options.json");
        (OptionsStore::new(path.clone()), path)
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn a_missing_file_gives_the_node_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let (options, path) = store(dir.path());
        let got = options.get("alpha");
        assert_eq!(got, ServerOptions::default());
        assert!(!got.auto_start);
        assert!(!got.auto_restart);
        assert!(!got.restart_when_unresponsive);
        assert_eq!(got.unresponsive_minutes, 10);
        assert_eq!(got.backup.mode, "auto");
        assert_eq!(got.backup.paths, None);
        assert_eq!(got.backup.max_total_bytes, None);
        // Read-only: nothing is created.
        assert!(!path.exists());
    }

    #[test]
    fn stored_keys_override_defaults_and_the_rest_stay_default() {
        let dir = tempfile::tempdir().unwrap();
        let (options, path) = store(dir.path());
        write(
            &path,
            r#"{"alpha": {"autoStart": true, "autoRestart": true, "unresponsiveMinutes": 3}}"#,
        );
        let got = options.get("alpha");
        assert!(got.auto_start);
        assert!(got.auto_restart);
        assert!(!got.restart_when_unresponsive);
        assert_eq!(got.unresponsive_minutes, 3);
        // Another server with no entry is all defaults.
        assert_eq!(options.get("beta"), ServerOptions::default());
    }

    #[test]
    fn backup_is_merged_one_level_down() {
        let dir = tempfile::tempdir().unwrap();
        let (options, path) = store(dir.path());
        write(
            &path,
            r#"{"alpha": {"backup": {"mode": "stop", "keepCount": 5, "maxTotalBytes": 1024,
                "paths": [{"path": "C:\\Saves", "label": "saves"}, {"label": "no path"}, "junk"]}}}"#,
        );
        let backup = options.get("alpha").backup;
        assert_eq!(backup.mode, "stop");
        assert_eq!(backup.keep_count, Some(5));
        assert_eq!(backup.keep_days, None, "unset key keeps its null default");
        assert_eq!(backup.max_total_bytes, Some(1024));
        assert_eq!(
            backup.paths,
            Some(vec![BackupPath {
                path: r"C:\Saves".into(),
                label: Some("saves".into()),
            }]),
            "entries without a string path are dropped"
        );
    }

    #[test]
    fn wrong_types_and_unknown_modes_fall_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let (options, path) = store(dir.path());
        write(
            &path,
            r#"{"alpha": {"autoStart": "yes", "unresponsiveMinutes": -4,
                "backup": {"mode": "sometimes", "keepCount": "3", "skipUnchanged": 1}}}"#,
        );
        let got = options.get("alpha");
        assert!(!got.auto_start);
        assert_eq!(got.unresponsive_minutes, 10);
        assert_eq!(got.backup.mode, "auto");
        assert_eq!(got.backup.keep_count, None);
        assert_eq!(got.backup.skip_unchanged, None);
    }

    #[test]
    fn a_server_entry_that_is_not_an_object_is_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let (options, path) = store(dir.path());
        write(&path, r#"{"alpha": true, "beta": [1, 2]}"#);
        assert_eq!(options.get("alpha"), ServerOptions::default());
        assert_eq!(options.get("beta"), ServerOptions::default());
    }

    #[test]
    fn a_damaged_file_reads_as_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let (options, path) = store(dir.path());
        write(&path, "{ not json");
        assert_eq!(options.get("alpha"), ServerOptions::default());
        // Still read-only: the damaged file is left as it is.
        assert_eq!(fs::read_to_string(&path).unwrap(), "{ not json");
    }

    #[test]
    fn unknown_keys_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let (options, path) = store(dir.path());
        write(
            &path,
            r#"{"alpha": {"someFutureKey": {"x": 1}, "autoStart": true}}"#,
        );
        assert!(options.get("alpha").auto_start);
    }

    #[test]
    fn reloads_when_node_changes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let (options, path) = store(dir.path());
        write(&path, r#"{"alpha": {"autoStart": false}}"#);
        assert!(!options.get("alpha").auto_start);

        // A longer text, so the change shows even on a coarse modification clock.
        write(
            &path,
            r#"{"alpha": {"autoStart": true, "autoRestart": true, "unresponsiveMinutes": 7}}"#,
        );
        let got = options.get("alpha");
        assert!(got.auto_start);
        assert!(got.auto_restart);
        assert_eq!(got.unresponsive_minutes, 7);
    }
}
