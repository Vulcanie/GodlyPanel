//! Backup settings: a server's own options over the panel-wide ones, and the checks on a `PUT .../backups/settings`
//! body with Node's limits and error codes.

use std::path::PathBuf;

use serde_json::Value;

use crate::specs::{validate_backup_paths, Env, PathInput};
use crate::types::BackupError;

/// One folder a server chose to back up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomPath {
    pub path: String,
    pub label: Option<String>,
    pub exclude: Vec<String>,
}

/// A server's own backup options (`options.backup`). `None` means not set: the panel-wide value applies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerBackupOptions {
    pub paths: Option<Vec<CustomPath>>,
    pub mode: Option<String>,
    pub keep_count: Option<i64>,
    pub keep_days: Option<i64>,
    pub keep_daily: Option<i64>,
    pub keep_weekly: Option<i64>,
    pub keep_monthly: Option<i64>,
    pub keep_manual: Option<i64>,
    pub skip_unchanged: Option<bool>,
    pub before_update: Option<bool>,
    pub format: Option<String>,
    pub level: Option<String>,
    pub max_total_bytes: Option<u64>,
}

/// The panel-wide `backups.*` configuration. `root` is the folder the servers' backup folders sit in (the caller
/// resolves a blank setting to the data folder's `backups`).
#[derive(Debug, Clone, PartialEq)]
pub struct PanelBackupConfig {
    pub root: PathBuf,
    pub format: String,
    pub level: String,
    pub keep_count: i64,
    pub keep_days: i64,
    pub keep_daily: i64,
    pub keep_weekly: i64,
    pub keep_monthly: i64,
    pub keep_manual: i64,
    pub skip_unchanged: bool,
    pub before_update: bool,
    pub min_free_gb: f64,
}

impl Default for PanelBackupConfig {
    fn default() -> Self {
        Self {
            root: PathBuf::new(),
            format: "zip".into(),
            level: "balanced".into(),
            keep_count: 10,
            keep_days: 0,
            keep_daily: 0,
            keep_weekly: 0,
            keep_monthly: 0,
            keep_manual: 0,
            skip_unchanged: true,
            before_update: true,
            min_free_gb: 2.0,
        }
    }
}

/// `None` leaves the setting alone, `Some(None)` clears it (JSON `null`), `Some(Some(v))` sets it.
pub type Patch<T> = Option<Option<T>>;

/// A validated `PUT .../backups/settings` body. Only the keys the body held are `Some`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsPatch {
    pub paths: Patch<Vec<CustomPath>>,
    pub mode: Option<String>,
    pub format: Patch<String>,
    pub level: Patch<String>,
    pub keep_count: Patch<i64>,
    pub keep_days: Patch<i64>,
    pub keep_daily: Patch<i64>,
    pub keep_weekly: Patch<i64>,
    pub keep_monthly: Patch<i64>,
    pub keep_manual: Patch<i64>,
    pub max_total_bytes: Patch<u64>,
    pub skip_unchanged: Patch<bool>,
    pub before_update: Patch<bool>,
}

/// Limits of each whole-number setting, as the route checks them: `(key, min, max)`.
const LIMITS: [(&str, i64, i64); 7] = [
    ("keepCount", 1, 3650),
    ("keepDays", 0, 3650),
    ("keepDaily", 0, 3650),
    ("keepWeekly", 0, 3650),
    ("keepMonthly", 0, 3650),
    ("keepManual", 0, 500),
    ("maxTotalBytes", 1_000_000, 10_000_000_000_000),
];

fn bad(code: &'static str, message: impl Into<String>) -> BackupError {
    BackupError::bad(code, message)
}

/// Text the way JavaScript's `String()` shows a plain value, for the label of a folder.
fn js_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        _ => "[object Object]".into(),
    }
}

fn path_inputs(items: &[Value]) -> Vec<PathInput> {
    items
        .iter()
        .map(|item| match item {
            Value::String(text) => PathInput {
                path: Some(text.clone()),
                label: None,
            },
            Value::Object(obj) => PathInput {
                path: obj.get("path").and_then(Value::as_str).map(str::to_string),
                label: match obj.get("label") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(js_text(value)),
                },
            },
            _ => PathInput {
                path: None,
                label: None,
            },
        })
        .collect()
}

/// Checks a whole-number value: `Ok(None)` for null (clear), `Ok(Some)` when it is an integer in range.
fn whole(key: &str, value: &Value, min: i64, max: i64) -> Result<Option<i64>, BackupError> {
    if value.is_null() {
        return Ok(None);
    }
    let fine = value
        .as_f64()
        .filter(|n| n.fract() == 0.0 && (min as f64..=max as f64).contains(n))
        .map(|n| n as i64);
    fine.map(Some).ok_or_else(|| {
        bad(
            "bad_number",
            format!("{key} must be a whole number from {min} to {max}, or null."),
        )
    })
}

fn boolean(key: &str, value: &Value) -> Result<Option<bool>, BackupError> {
    match value {
        Value::Null => Ok(None),
        Value::Bool(flag) => Ok(Some(*flag)),
        _ => Err(bad(
            "bad_bool",
            format!("{key} must be true, false or null."),
        )),
    }
}

/// Reads a settings body. Checks run in the route's order, and the first failure is the error returned, so nothing is
/// saved when any check fails.
pub fn parse_patch(body: &Value, env: &Env) -> Result<SettingsPatch, BackupError> {
    let empty = serde_json::Map::new();
    let obj = body.as_object().unwrap_or(&empty);
    let get = |key: &str| obj.get(key);
    let mut patch = SettingsPatch::default();

    if let Some(paths) = get("paths") {
        patch.paths = match paths {
            Value::Null => Some(None),
            Value::Array(items) => {
                let clean = validate_backup_paths(&path_inputs(items), env)?;
                Some(Some(
                    clean
                        .into_iter()
                        .map(|p| CustomPath {
                            path: p.path,
                            label: p.label,
                            exclude: Vec::new(),
                        })
                        .collect(),
                ))
            }
            _ => return Err(bad("bad_paths", "The backup folders must be a list.")),
        };
    }
    if let Some(mode) = get("mode") {
        match mode.as_str() {
            Some(text @ ("auto" | "stop" | "live")) => patch.mode = Some(text.to_string()),
            _ => {
                return Err(bad(
                    "bad_mode",
                    "mode must be \"auto\", \"stop\" or \"live\".",
                ))
            }
        }
    }
    if let Some(format) = get("format") {
        patch.format = match format {
            Value::Null => Some(None),
            Value::String(text) if matches!(text.as_str(), "zip" | "zstd" | "xz") => {
                Some(Some(text.clone()))
            }
            _ => {
                return Err(bad(
                    "bad_format",
                    "format must be \"zip\", \"zstd\", \"xz\" or null.",
                ))
            }
        };
    }
    if let Some(level) = get("level") {
        patch.level = match level {
            Value::Null => Some(None),
            Value::String(text) if matches!(text.as_str(), "fast" | "balanced" | "max") => {
                Some(Some(text.clone()))
            }
            _ => {
                return Err(bad(
                    "bad_level",
                    "level must be \"fast\", \"balanced\", \"max\" or null.",
                ))
            }
        };
    }
    let mut numbers: [Option<Option<i64>>; 7] = [None; 7];
    for (slot, (key, min, max)) in numbers.iter_mut().zip(LIMITS) {
        if let Some(value) = get(key) {
            *slot = Some(whole(key, value, min, max)?);
        }
    }
    let [keep_count, keep_days, keep_daily, keep_weekly, keep_monthly, keep_manual, max_total] =
        numbers;
    patch.keep_count = keep_count;
    patch.keep_days = keep_days;
    patch.keep_daily = keep_daily;
    patch.keep_weekly = keep_weekly;
    patch.keep_monthly = keep_monthly;
    patch.keep_manual = keep_manual;
    patch.max_total_bytes = max_total.map(|value| value.map(|n| n as u64));

    if let Some(value) = get("skipUnchanged") {
        patch.skip_unchanged = Some(boolean("skipUnchanged", value)?);
    }
    if let Some(value) = get("beforeUpdate") {
        patch.before_update = Some(boolean("beforeUpdate", value)?);
    }
    Ok(patch)
}

/// Applies a checked patch to a server's options.
pub fn apply_patch(options: &mut ServerBackupOptions, patch: SettingsPatch) {
    if let Some(paths) = patch.paths {
        options.paths = paths;
    }
    if let Some(mode) = patch.mode {
        options.mode = Some(mode);
    }
    if let Some(format) = patch.format {
        options.format = format;
    }
    if let Some(level) = patch.level {
        options.level = level;
    }
    if let Some(value) = patch.keep_count {
        options.keep_count = value;
    }
    if let Some(value) = patch.keep_days {
        options.keep_days = value;
    }
    if let Some(value) = patch.keep_daily {
        options.keep_daily = value;
    }
    if let Some(value) = patch.keep_weekly {
        options.keep_weekly = value;
    }
    if let Some(value) = patch.keep_monthly {
        options.keep_monthly = value;
    }
    if let Some(value) = patch.keep_manual {
        options.keep_manual = value;
    }
    if let Some(value) = patch.max_total_bytes {
        options.max_total_bytes = value;
    }
    if let Some(value) = patch.skip_unchanged {
        options.skip_unchanged = value;
    }
    if let Some(value) = patch.before_update {
        options.before_update = value;
    }
}

/// The mode a backup runs in: `"stop"` or `"live"`. The request wins, then the server's own setting, then `auto`, which is
/// live when the game can save on command (`can_save`: a save command plus RCON), else stop.
pub fn resolve_mode(
    requested: Option<&str>,
    options: &ServerBackupOptions,
    can_save: bool,
) -> &'static str {
    let wanted = requested.or(options.mode.as_deref()).unwrap_or("auto");
    match wanted {
        "stop" => "stop",
        "live" => "live",
        _ if can_save => "live",
        _ => "stop",
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use serde_json::json;

    fn env() -> Env {
        Env {
            home: Some(PathBuf::from(r"C:\Users\pat")),
            temp_dir: PathBuf::from(r"C:\Users\pat\AppData\Local\Temp"),
            ..Env::default()
        }
    }

    fn err(body: Value) -> (&'static str, String) {
        let e = parse_patch(&body, &env()).unwrap_err();
        (e.code, e.message)
    }

    #[test]
    fn keep_limits_and_null() {
        assert_eq!(
            parse_patch(&json!({"keepManual": 500}), &env())
                .unwrap()
                .keep_manual,
            Some(Some(500))
        );
        assert_eq!(err(json!({"keepManual": 501})).0, "bad_number");
        assert_eq!(err(json!({"keepDaily": -1})).0, "bad_number");
        assert_eq!(err(json!({"keepWeekly": 1.5})).0, "bad_number");
        assert_eq!(err(json!({"keepCount": 0})).0, "bad_number");
        assert_eq!(err(json!({"keepCount": "3"})).0, "bad_number");
        let (_, message) = err(json!({"keepCount": 0}));
        assert_eq!(
            message,
            "keepCount must be a whole number from 1 to 3650, or null."
        );
        assert_eq!(
            parse_patch(&json!({"keepDays": null}), &env())
                .unwrap()
                .keep_days,
            Some(None)
        );
        assert_eq!(
            parse_patch(&json!({"keepDays": 2.0}), &env())
                .unwrap()
                .keep_days,
            Some(Some(2))
        );
    }

    #[test]
    fn max_total_bytes_range() {
        assert_eq!(err(json!({"maxTotalBytes": 999_999})).0, "bad_number");
        assert_eq!(
            parse_patch(&json!({"maxTotalBytes": 1_000_000}), &env())
                .unwrap()
                .max_total_bytes,
            Some(Some(1_000_000))
        );
        assert_eq!(
            err(json!({"maxTotalBytes": 10_000_000_000_001u64})).0,
            "bad_number"
        );
    }

    #[test]
    fn enums_and_bools() {
        assert_eq!(err(json!({"mode": "always"})).0, "bad_mode");
        assert_eq!(err(json!({"mode": null})).0, "bad_mode");
        assert_eq!(
            parse_patch(&json!({"mode": "live"}), &env())
                .unwrap()
                .mode
                .as_deref(),
            Some("live")
        );
        assert_eq!(err(json!({"format": "rar"})).0, "bad_format");
        assert_eq!(err(json!({"format": "__proto__"})).0, "bad_format");
        assert_eq!(err(json!({"format": ["zip"]})).0, "bad_format");
        assert_eq!(
            parse_patch(&json!({"format": null}), &env())
                .unwrap()
                .format,
            Some(None)
        );
        assert_eq!(err(json!({"level": "ultra"})).0, "bad_level");
        assert_eq!(err(json!({"skipUnchanged": "yes"})).0, "bad_bool");
        assert_eq!(err(json!({"beforeUpdate": 1})).0, "bad_bool");
        assert_eq!(
            parse_patch(&json!({"skipUnchanged": null}), &env())
                .unwrap()
                .skip_unchanged,
            Some(None)
        );
    }

    #[test]
    fn paths_are_checked_like_node() {
        assert_eq!(err(json!({"paths": "C:\\x"})).0, "bad_paths");
        assert_eq!(err(json!({"paths": ["relative\\x"]})).0, "bad_paths");
        assert_eq!(err(json!({"paths": [{"label": "no path"}]})).0, "bad_paths");
        assert_eq!(err(json!({"paths": ["%SystemRoot%\\Temp"]})).0, "bad_paths");
        assert_eq!(err(json!({"paths": ["%USERPROFILE%"]})).0, "bad_paths");
        assert_eq!(
            err(json!({"paths": ["D:\\a\\World", "E:\\b\\World"]})).0,
            "bad_paths"
        );
        let patch = parse_patch(
            &json!({"paths": [{"path": "D:\\Servers\\World", "label": " Map "}]}),
            &env(),
        )
        .unwrap();
        let Some(Some(list)) = patch.paths else {
            panic!("paths")
        };
        assert_eq!(list[0].path, "D:\\Servers\\World");
        assert_eq!(list[0].label.as_deref(), Some("Map"));
        assert_eq!(
            parse_patch(&json!({"paths": null}), &env()).unwrap().paths,
            Some(None)
        );
    }

    #[test]
    fn apply_and_resolve() {
        let mut options = ServerBackupOptions {
            keep_count: Some(4),
            ..ServerBackupOptions::default()
        };
        let patch = parse_patch(&json!({"keepCount": null, "mode": "stop"}), &env()).unwrap();
        apply_patch(&mut options, patch);
        assert_eq!(options.keep_count, None);
        assert_eq!(options.mode.as_deref(), Some("stop"));
        assert_eq!(resolve_mode(None, &options, true), "stop");
        assert_eq!(resolve_mode(Some("live"), &options, false), "live");
        options.mode = Some("auto".into());
        assert_eq!(resolve_mode(None, &options, true), "live");
        assert_eq!(resolve_mode(None, &options, false), "stop");
    }

    #[test]
    fn empty_body_is_empty_patch() {
        assert_eq!(
            parse_patch(&json!({}), &env()).unwrap(),
            SettingsPatch::default()
        );
    }
}
