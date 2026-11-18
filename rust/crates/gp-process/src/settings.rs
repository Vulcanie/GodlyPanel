//! The panel settings the process engine needs, read from `<data>/config.json` (the `recovery` and `startup`
//! sections; see `config/configSchema.js` for the defaults and limits).
//!
//! The Node side owns the file and writes it, so this store only reads. A value that is missing, not a number,
//! or outside its limit is handled the way `coerceConfig` handles it: a missing or non-numeric value gives the
//! default, and a number out of range is clamped. A file written by a newer schema is not interpreted at all, so
//! the defaults apply, as Node does. The file is reloaded when its size or modification time changes.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Map, Value};

use crate::store::{file_stamp, lock, FileStamp};

/// The schema version this code understands. Matches `CURRENT_SCHEMA_VERSION` in `configSchema.js`.
const CURRENT_SCHEMA_VERSION: u64 = 1;

/// When a server counts as crashed, and how many restarts the panel allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recovery {
    /// Seconds a server must be down before it counts as crashed.
    pub grace_sec: u32,
    /// Automatic restarts allowed within `window_min` before the panel gives up.
    pub max_restarts: u32,
    /// The window for counting restarts, in minutes.
    pub window_min: u32,
    /// Minutes a restarted server gets to come online.
    pub startup_grace_min: u32,
}

/// Start-with-the-panel behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Startup {
    /// Seconds between starting two servers that are set to start with the panel.
    pub auto_start_delay_sec: u32,
}

impl Default for Recovery {
    fn default() -> Self {
        Self {
            grace_sec: 45,
            max_restarts: 3,
            window_min: 15,
            startup_grace_min: 10,
        }
    }
}

impl Default for Startup {
    fn default() -> Self {
        Self {
            auto_start_delay_sec: 20,
        }
    }
}

#[derive(Default)]
struct Cache {
    /// The file as it was when `root` was read.
    stamp: Option<FileStamp>,
    /// The parsed file, or `None` when it is missing, damaged or not an object.
    root: Option<Map<String, Value>>,
}

/// The panel settings used by the process engine, kept in step with `config.json`.
pub struct SettingsStore {
    path: PathBuf,
    cache: Mutex<Cache>,
}

impl SettingsStore {
    /// A store backed by the file at `path`. The file is read on first use.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            cache: Mutex::new(Cache::default()),
        }
    }

    /// The crash-recovery settings. Missing or invalid values give the defaults.
    pub fn recovery(&self) -> Recovery {
        let root = self.root();
        let section = section(root.as_ref(), "recovery");
        let defaults = Recovery::default();
        Recovery {
            grace_sec: int_in(section, "graceSec", defaults.grace_sec, 10, 3600),
            max_restarts: int_in(section, "maxRestarts", defaults.max_restarts, 1, 50),
            window_min: int_in(section, "windowMin", defaults.window_min, 1, 1440),
            startup_grace_min: int_in(
                section,
                "startupGraceMin",
                defaults.startup_grace_min,
                1,
                120,
            ),
        }
    }

    /// The start-with-the-panel settings. A missing or invalid value gives the default.
    pub fn startup(&self) -> Startup {
        let root = self.root();
        let section = section(root.as_ref(), "startup");
        let defaults = Startup::default();
        Startup {
            auto_start_delay_sec: int_in(
                section,
                "autoStartDelaySec",
                defaults.auto_start_delay_sec,
                0,
                600,
            ),
        }
    }

    /// How often every server is polled, in milliseconds (`polling.serversMs`).
    pub fn poll_interval_ms(&self) -> u32 {
        let root = self.root();
        int_in(
            section(root.as_ref(), "polling"),
            "serversMs",
            7500,
            2000,
            120_000,
        )
    }

    /// The window mode a server gets when it has none of its own (`servers.defaultWindowMode`): `hidden` unless the file says
    /// `minimized` or `windowless`.
    pub fn default_window_mode(&self) -> String {
        let root = self.root();
        let mode = section(root.as_ref(), "servers")
            .and_then(|s| s.get("defaultWindowMode"))
            .and_then(Value::as_str);
        match mode {
            Some(m @ ("minimized" | "windowless")) => m.to_string(),
            _ => "hidden".to_string(),
        }
    }

    /// The parsed file, reloaded first if it has changed. A file from a newer schema counts as missing.
    fn root(&self) -> Option<Map<String, Value>> {
        let mut cache = lock(&self.cache);
        let now = file_stamp(&self.path);
        if now != cache.stamp {
            cache.root = read_root(&self.path);
            cache.stamp = now;
        }
        cache.root.clone()
    }
}

/// Reads `config.json` the way the Node side does at startup: a damaged file falls back to its `.bak` copy, and
/// a file from a newer schema is not used.
fn read_root(path: &Path) -> Option<Map<String, Value>> {
    let Ok(Some(Value::Object(map))) = gp_store::atomic::read_json_strict(path) else {
        return None;
    };
    let newer = map
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .is_some_and(|version| version > CURRENT_SCHEMA_VERSION);
    if newer {
        return None;
    }
    Some(map)
}

fn section<'a>(root: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Map<String, Value>> {
    root?.get(key)?.as_object()
}

/// A whole number from a section. Numbers and numeric text are accepted, as `coerceConfig` accepts them; the value
/// is rounded and clamped to `[min, max]`. Anything else gives `default`.
fn int_in(
    section: Option<&Map<String, Value>>,
    key: &str,
    default: u32,
    min: u32,
    max: u32,
) -> u32 {
    let Some(value) = section.and_then(|s| s.get(key)) else {
        return default;
    };
    let number = match value {
        Value::Number(n) => n.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    match number {
        Some(n) if n.is_finite() => n.round().clamp(f64::from(min), f64::from(max)) as u32,
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::fs;

    fn store(dir: &Path) -> (SettingsStore, PathBuf) {
        let path = dir.join("config.json");
        (SettingsStore::new(path.clone()), path)
    }

    #[test]
    fn a_missing_file_gives_the_node_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, path) = store(dir.path());
        assert_eq!(settings.recovery(), Recovery::default());
        assert_eq!(settings.startup(), Startup::default());
        assert_eq!(settings.recovery().grace_sec, 45);
        assert_eq!(settings.recovery().max_restarts, 3);
        assert_eq!(settings.recovery().window_min, 15);
        assert_eq!(settings.recovery().startup_grace_min, 10);
        assert_eq!(settings.startup().auto_start_delay_sec, 20);
        // Read-only: nothing is created.
        assert!(!path.exists());
    }

    #[test]
    fn stored_values_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, path) = store(dir.path());
        fs::write(
            &path,
            r#"{"schemaVersion": 1,
                "recovery": {"graceSec": 90, "maxRestarts": 5, "windowMin": 30, "startupGraceMin": 4},
                "startup": {"autoStartDelaySec": 0}, "http": {"port": 3000}}"#,
        )
        .unwrap();
        assert_eq!(
            settings.recovery(),
            Recovery {
                grace_sec: 90,
                max_restarts: 5,
                window_min: 30,
                startup_grace_min: 4,
            }
        );
        assert_eq!(settings.startup().auto_start_delay_sec, 0);
    }

    #[test]
    fn a_partial_section_fills_the_rest_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, path) = store(dir.path());
        fs::write(&path, r#"{"recovery": {"maxRestarts": 7}}"#).unwrap();
        let got = settings.recovery();
        assert_eq!(got.max_restarts, 7);
        assert_eq!(got.grace_sec, 45);
        assert_eq!(settings.startup(), Startup::default());
    }

    #[test]
    fn numbers_are_clamped_rounded_and_numeric_text_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, path) = store(dir.path());
        fs::write(
            &path,
            r#"{"recovery": {"graceSec": 2, "maxRestarts": 999, "windowMin": "12.6", "startupGraceMin": 0},
                "startup": {"autoStartDelaySec": 9999}}"#,
        )
        .unwrap();
        let got = settings.recovery();
        assert_eq!(got.grace_sec, 10, "below the minimum is clamped up");
        assert_eq!(got.max_restarts, 50, "above the maximum is clamped down");
        assert_eq!(got.window_min, 13, "rounded");
        assert_eq!(got.startup_grace_min, 1);
        assert_eq!(settings.startup().auto_start_delay_sec, 600);
    }

    #[test]
    fn invalid_values_give_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, path) = store(dir.path());
        fs::write(
            &path,
            r#"{"recovery": {"graceSec": "soon", "maxRestarts": null, "windowMin": true},
                "startup": "not an object"}"#,
        )
        .unwrap();
        assert_eq!(settings.recovery(), Recovery::default());
        assert_eq!(settings.startup(), Startup::default());
    }

    #[test]
    fn a_newer_schema_is_not_interpreted() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, path) = store(dir.path());
        fs::write(
            &path,
            r#"{"schemaVersion": 2, "recovery": {"graceSec": 120}}"#,
        )
        .unwrap();
        assert_eq!(settings.recovery(), Recovery::default());
    }

    #[test]
    fn a_damaged_file_with_no_backup_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, path) = store(dir.path());
        fs::write(&path, "{ broken").unwrap();
        assert_eq!(settings.recovery(), Recovery::default());
        assert_eq!(settings.startup(), Startup::default());
    }

    #[test]
    fn a_damaged_file_falls_back_to_its_backup_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, path) = store(dir.path());
        let mut bak = path.clone().into_os_string();
        bak.push(".bak");
        fs::write(&bak, r#"{"recovery": {"graceSec": 60}}"#).unwrap();
        fs::write(&path, "{ broken").unwrap();
        assert_eq!(settings.recovery().grace_sec, 60);
    }

    #[test]
    fn reloads_when_node_changes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, path) = store(dir.path());
        fs::write(&path, r#"{"recovery": {"graceSec": 45}}"#).unwrap();
        assert_eq!(settings.recovery().grace_sec, 45);

        // A longer text, so the change shows even on a coarse modification clock.
        fs::write(
            &path,
            r#"{"recovery": {"graceSec": 300}, "startup": {"autoStartDelaySec": 5}}"#,
        )
        .unwrap();
        assert_eq!(settings.recovery().grace_sec, 300);
        assert_eq!(settings.startup().auto_start_delay_sec, 5);
    }
}
