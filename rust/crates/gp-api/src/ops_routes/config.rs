//! The panel settings the backup code reads: `config.json`'s `backups` and `notifications` sections, and each server's
//! `options.backup` in `state/server-options.json`. Both are read as JSON on each use, because Node's settings route still
//! writes `config.json`. Only the keys the backup code needs are read; the rest of the file is not touched here.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use gp_backup::destinations::OffsiteConfig;
use gp_backup::ports::ConfigView;
use gp_backup::settings::{
    CustomPath, PanelBackupConfig, Patch, ServerBackupOptions, SettingsPatch,
};
use gp_core::paths::DataDirs;
use serde_json::{json, Map, Value};

/// `config.json` as JSON, or `Null` when it is missing or damaged (every key then takes its default).
pub fn read_config(dirs: &DataDirs) -> Value {
    std::fs::read_to_string(dirs.config_path())
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null)
}

/// The folder every server's backups go in: `backups.dir`, or `<data folder>/backups` when that is blank.
pub fn backup_root(dirs: &DataDirs, config: &Value) -> PathBuf {
    match config
        .pointer("/backups/dir")
        .and_then(Value::as_str)
        .map(str::trim)
    {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => dirs.data_dir.join("backups"),
    }
}

fn whole(config: &Value, key: &str, default: i64) -> i64 {
    config
        .pointer(key)
        .and_then(Value::as_i64)
        .unwrap_or(default)
}

fn flag(config: &Value, key: &str, default: bool) -> bool {
    config
        .pointer(key)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn text(config: &Value, key: &str, default: &str) -> String {
    config
        .pointer(key)
        .and_then(Value::as_str)
        .unwrap_or(default)
        .to_string()
}

/// The panel-wide backup settings, from a config document. Missing keys take the schema's defaults.
pub fn panel_from(config: &Value, root: PathBuf) -> PanelBackupConfig {
    let defaults = PanelBackupConfig::default();
    PanelBackupConfig {
        root,
        format: text(config, "/backups/format", &defaults.format),
        level: text(config, "/backups/level", &defaults.level),
        keep_count: whole(config, "/backups/keepCount", defaults.keep_count),
        keep_days: whole(config, "/backups/keepDays", defaults.keep_days),
        keep_daily: whole(config, "/backups/keepDaily", defaults.keep_daily),
        keep_weekly: whole(config, "/backups/keepWeekly", defaults.keep_weekly),
        keep_monthly: whole(config, "/backups/keepMonthly", defaults.keep_monthly),
        keep_manual: whole(config, "/backups/keepManual", defaults.keep_manual),
        skip_unchanged: flag(config, "/backups/skipUnchanged", defaults.skip_unchanged),
        before_update: flag(config, "/backups/beforeUpdate", defaults.before_update),
        min_free_gb: config
            .pointer("/backups/minFreeGB")
            .and_then(Value::as_f64)
            .unwrap_or(defaults.min_free_gb),
    }
}

/// One server's `options.backup`, from the stored options object. A key with the wrong type is not set.
pub fn options_from(stored: Option<&Value>) -> ServerBackupOptions {
    let Some(own) = stored
        .and_then(|s| s.get("backup"))
        .and_then(Value::as_object)
    else {
        return ServerBackupOptions::default();
    };
    let number = |key: &str| own.get(key).and_then(Value::as_i64);
    let string = |key: &str| own.get(key).and_then(Value::as_str).map(str::to_string);
    ServerBackupOptions {
        paths: own.get("paths").and_then(Value::as_array).map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let path = item.get("path").and_then(Value::as_str)?;
                    Some(CustomPath {
                        path: path.to_string(),
                        label: item
                            .get("label")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        exclude: Vec::new(),
                    })
                })
                .collect()
        }),
        mode: string("mode"),
        keep_count: number("keepCount"),
        keep_days: number("keepDays"),
        keep_daily: number("keepDaily"),
        keep_weekly: number("keepWeekly"),
        keep_monthly: number("keepMonthly"),
        keep_manual: number("keepManual"),
        skip_unchanged: own.get("skipUnchanged").and_then(Value::as_bool),
        before_update: own.get("beforeUpdate").and_then(Value::as_bool),
        format: string("format"),
        level: string("level"),
        max_total_bytes: own.get("maxTotalBytes").and_then(Value::as_u64),
    }
}

/// A validated settings body as the stored `options.backup` keys Node writes them: only the keys the body held, `null`
/// where the body said null, in the order the route reads them.
pub fn patch_json(patch: &SettingsPatch) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(paths) = &patch.paths {
        let value = match paths {
            None => Value::Null,
            Some(list) => Value::Array(
                list.iter()
                    .map(|p| {
                        let mut item = Map::new();
                        item.insert("path".into(), json!(p.path));
                        if let Some(label) = p.label.as_deref().filter(|l| !l.is_empty()) {
                            item.insert("label".into(), json!(label));
                        }
                        Value::Object(item)
                    })
                    .collect(),
            ),
        };
        out.insert("paths".into(), value);
    }
    if let Some(mode) = &patch.mode {
        out.insert("mode".into(), json!(mode));
    }
    let text = |out: &mut Map<String, Value>, key: &str, value: &Patch<String>| {
        if let Some(v) = value {
            out.insert(key.into(), v.as_ref().map_or(Value::Null, |s| json!(s)));
        }
    };
    text(&mut out, "format", &patch.format);
    text(&mut out, "level", &patch.level);
    let numbers: [(&str, &Patch<i64>); 6] = [
        ("keepCount", &patch.keep_count),
        ("keepDays", &patch.keep_days),
        ("keepDaily", &patch.keep_daily),
        ("keepWeekly", &patch.keep_weekly),
        ("keepMonthly", &patch.keep_monthly),
        ("keepManual", &patch.keep_manual),
    ];
    for (key, value) in numbers {
        if let Some(v) = value {
            out.insert(key.into(), v.map_or(Value::Null, |n| json!(n)));
        }
    }
    if let Some(v) = &patch.max_total_bytes {
        out.insert("maxTotalBytes".into(), v.map_or(Value::Null, |n| json!(n)));
    }
    if let Some(v) = &patch.skip_unchanged {
        out.insert("skipUnchanged".into(), v.map_or(Value::Null, |b| json!(b)));
    }
    if let Some(v) = &patch.before_update {
        out.insert("beforeUpdate".into(), v.map_or(Value::Null, |b| json!(b)));
    }
    out
}

/// The panel's settings as the backup code reads them, plus the lock that keeps `server-options.json` writes in turn.
pub struct PanelConfig {
    dirs: DataDirs,
    write: Mutex<()>,
}

impl PanelConfig {
    pub fn new(dirs: DataDirs) -> Self {
        Self {
            dirs,
            write: Mutex::new(()),
        }
    }

    /// The data folder's settings file, read now.
    pub fn document(&self) -> Value {
        read_config(&self.dirs)
    }

    /// The folder every server's backup folder sits in.
    pub fn root(&self) -> PathBuf {
        backup_root(&self.dirs, &self.document())
    }

    /// `notifications.destinationStaleHours`, the default 24.
    pub fn stale_hours(&self) -> i64 {
        whole(&self.document(), "/notifications/destinationStaleHours", 24)
    }

    /// The file holding every server's options.
    pub fn options_path(&self) -> PathBuf {
        options_file(&self.dirs.data_dir)
    }

    /// Writes a server's `options.backup` keys (`patch`), keeping every other key. Shallow, as Node's `setOptions`.
    pub fn save_server_backup(&self, name: &str, patch: Map<String, Value>) -> Result<(), String> {
        let _turn = self.write.lock().unwrap_or_else(|e| e.into_inner());
        let file = self.options_path();
        let mut all = match gp_store::atomic::read_json(&file) {
            Ok(Some(Value::Object(map))) => map,
            Ok(_) => Map::new(),
            Err(err) => return Err(err.to_string()),
        };
        let mut own = all
            .get(name)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut backup = own
            .get("backup")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (key, value) in patch {
            backup.insert(key, value);
        }
        own.insert("backup".into(), Value::Object(backup));
        all.insert(name.to_string(), Value::Object(own));
        gp_store::atomic::write_json_atomic(&file, &Value::Object(all)).map_err(|e| e.to_string())
    }
}

/// `state/server-options.json` under a data folder (the file the Node app and the process engine both read).
pub fn options_file(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("server-options.json")
}

impl ConfigView for PanelConfig {
    fn panel(&self) -> PanelBackupConfig {
        let config = self.document();
        panel_from(&config, backup_root(&self.dirs, &config))
    }

    fn server_options(&self, server: &str) -> ServerBackupOptions {
        let all = match gp_store::atomic::read_json(&self.options_path()) {
            Ok(Some(Value::Object(map))) => map,
            _ => Map::new(),
        };
        options_from(all.get(server))
    }
}

impl OffsiteConfig for PanelConfig {
    fn local_backup_dir(&self) -> PathBuf {
        self.root()
    }

    fn keep_count(&self) -> i64 {
        whole(&self.document(), "/backups/keepCount", 10)
    }

    fn keep_days(&self) -> i64 {
        whole(&self.document(), "/backups/keepDays", 0)
    }

    fn stale_hours(&self) -> i64 {
        PanelConfig::stale_hours(self)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use gp_backup::settings::apply_patch;

    #[test]
    fn missing_config_takes_the_schema_defaults() {
        let root = PathBuf::from("/data/backups");
        let panel = panel_from(&Value::Null, root.clone());
        assert_eq!(panel.root, root);
        assert_eq!(panel.format, "zip");
        assert_eq!(panel.level, "balanced");
        assert_eq!(panel.keep_count, 10);
        assert!(panel.skip_unchanged && panel.before_update);
        assert_eq!(panel.min_free_gb, 2.0);
    }

    #[test]
    fn blank_backup_dir_means_the_data_folder() {
        let dirs = DataDirs {
            data_dir: PathBuf::from("/data"),
            secrets_dir: PathBuf::from("/secrets"),
            ui_dir: None,
        };
        let blank = json!({ "backups": { "dir": "   " } });
        assert_eq!(
            backup_root(&dirs, &blank),
            PathBuf::from("/data").join("backups")
        );
        let set = json!({ "backups": { "dir": "D:\\Saves" } });
        assert_eq!(backup_root(&dirs, &set), PathBuf::from("D:\\Saves"));
    }

    #[test]
    fn stored_options_read_typed_and_skip_wrong_types() {
        let stored = json!({ "backup": {
            "paths": [{ "path": "C:\\World", "label": "World" }, { "label": "no path" }],
            "mode": "live", "keepCount": 4, "keepDays": null, "skipUnchanged": false,
            "format": "zstd", "maxTotalBytes": 5000000
        }});
        let options = options_from(Some(&stored));
        let paths = options.paths.expect("paths");
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].label.as_deref(), Some("World"));
        assert_eq!(options.mode.as_deref(), Some("live"));
        assert_eq!(options.keep_count, Some(4));
        assert_eq!(options.keep_days, None);
        assert_eq!(options.skip_unchanged, Some(false));
        assert_eq!(options.format.as_deref(), Some("zstd"));
        assert_eq!(options.max_total_bytes, Some(5_000_000));
        assert_eq!(options_from(None), ServerBackupOptions::default());
    }

    #[test]
    fn a_patch_round_trips_through_the_stored_shape() {
        let mut options = ServerBackupOptions::default();
        let patch = SettingsPatch {
            paths: Some(Some(vec![CustomPath {
                path: "C:\\World".into(),
                label: None,
                exclude: vec![],
            }])),
            mode: Some("stop".into()),
            keep_count: Some(Some(3)),
            skip_unchanged: Some(None),
            ..SettingsPatch::default()
        };
        let stored = Value::Object(patch_json(&patch));
        assert_eq!(
            stored,
            json!({ "paths": [{ "path": "C:\\World" }], "mode": "stop", "keepCount": 3, "skipUnchanged": null })
        );
        apply_patch(&mut options, patch);
        let back = options_from(Some(&json!({ "backup": stored })));
        assert_eq!(back.mode.as_deref(), Some("stop"));
        assert_eq!(back.keep_count, Some(3));
    }

    #[test]
    fn saving_keeps_the_other_keys_of_the_options_file() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = DataDirs {
            data_dir: dir.path().to_path_buf(),
            secrets_dir: dir.path().join("secrets"),
            ui_dir: None,
        };
        std::fs::create_dir_all(dir.path().join("state")).unwrap();
        std::fs::write(
            options_file(dir.path()),
            r#"{"Alpha":{"autoStart":true,"backup":{"mode":"live","unknown":1}}}"#,
        )
        .unwrap();
        let config = PanelConfig::new(dirs);
        let mut patch = Map::new();
        patch.insert("keepDays".into(), json!(7));
        config.save_server_backup("Alpha", patch).unwrap();
        let text = std::fs::read_to_string(options_file(dir.path())).unwrap();
        let saved: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(saved["Alpha"]["autoStart"], true);
        assert_eq!(saved["Alpha"]["backup"]["mode"], "live");
        assert_eq!(saved["Alpha"]["backup"]["unknown"], 1);
        assert_eq!(saved["Alpha"]["backup"]["keepDays"], 7);
        assert_eq!(config.server_options("Alpha").keep_days, Some(7));
    }
}
