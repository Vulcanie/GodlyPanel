//! Panel area: the parts the bundle routes share (export and import, ADR-017): the game templates the bundle code reads, the
//! route state, the answers for a refused or failed bundle operation, and the ids of the jobs. Node's `services/bundleImport.js`
//! and `serverBundle.js` read the same templates (`data/gameTemplates.js`) through `templateOfServer`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::response::Response;
use gp_bundle::{BundleError, Catalog, GameInfo};
use gp_process::activity::{Activity, ActivityEvent, Level};
use serde_json::{json, Map, Value};

use super::bundle_export::ExportJobs;
use super::bundle_import::ImportJobs;
use crate::ops_routes::adapters::activity_listener;
use crate::panel::PanelHost;
use crate::routes::error_response;

/// The built-in game templates (the same list the look area serves).
const INLINE: &str = include_str!("../look/inline_templates.json");

/// How long a finished job (and a finished export's file) is kept for the page to read it.
pub const JOB_EXPIRY: Duration = Duration::from_secs(30 * 60);
/// The most finished jobs remembered per kind.
pub const MAX_REMEMBERED: usize = 20;

/// What the bundle routes share: the panel host, the activity log, and the two job stores.
pub struct BundleHost {
    pub panel: Arc<PanelHost>,
    pub activity: Activity,
    pub exports: ExportJobs,
    pub imports: ImportJobs,
}

impl BundleHost {
    /// The state of the bundle routes, with its activity log under the data folder's `state`.
    pub fn new(panel: Arc<PanelHost>) -> Arc<BundleHost> {
        let log = panel
            .content
            .dirs
            .data_dir
            .join("state")
            .join("activity.jsonl");
        let activity = Activity::new(log, Some(activity_listener(panel.process.clone())));
        Arc::new(BundleHost {
            panel,
            activity,
            exports: ExportJobs::default(),
            imports: ImportJobs::default(),
        })
    }

    /// The data folder.
    pub fn data_dir(&self) -> PathBuf {
        self.panel.content.dirs.data_dir.clone()
    }

    /// Writes one activity line about a server (`type`, `server`, `level`, `message`, optional `data`).
    pub fn log(
        &self,
        kind: &str,
        server: Option<&str>,
        level: Level,
        message: String,
        data: Option<Value>,
    ) {
        self.activity.log(ActivityEvent {
            kind: kind.to_string(),
            server: server.map(str::to_string),
            level,
            message,
            data,
        });
    }
}

/// A bundle error as its answer: the status, the message and the stable code.
pub fn bundle_error(err: &BundleError) -> Response {
    error_response(err.status(), err.message(), Some(err.code()))
}

/// What the person hears for a failure that is not theirs to see (the real error goes to the log).
pub fn generic_failure(code: &'static str) -> BundleError {
    BundleError::new(
        code,
        500,
        "The request failed. The panel's log has the details.",
    )
}

/// Whether a text is a job id (a lower- or upper-case UUID). Anything else is "no such job" before any lookup.
pub fn is_job_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// A new random job id, in the UUID form Node uses (version 4).
pub fn new_job_id() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::getrandom(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// The current time as an ISO-8601 text, as Node's `new Date().toISOString()` writes it.
pub fn now_iso() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// Node's `slugify`: lower case, runs of other characters as one dash, no dash at either end, at most 40 characters.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in name.to_ascii_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    out.trim_matches('-').chars().take(40).collect()
}

/// The built-in templates, parsed once.
pub fn templates() -> &'static [Value] {
    static LIST: OnceLock<Vec<Value>> = OnceLock::new();
    LIST.get_or_init(|| serde_json::from_str::<Vec<Value>>(INLINE).unwrap_or_default())
}

/// A stored app id as text (Node's `String(value ?? "")`).
fn app_id_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// The template a server record came from (Node's `templateOfServer`): the first of its type, with the matching store app id
/// preferred, since two templates can share a type.
pub fn template_of(server: &Map<String, Value>) -> Option<&'static Value> {
    let kind = server.get("type").and_then(Value::as_str)?;
    let app = app_id_text(server.get("updateAppId"));
    let same: Vec<&'static Value> = templates()
        .iter()
        .filter(|t| t.get("type").and_then(Value::as_str) == Some(kind))
        .collect();
    same.iter()
        .copied()
        .find(|t| {
            t.get("updateAppId")
                .and_then(Value::as_str)
                .is_some_and(|u| !u.is_empty() && u == app)
        })
        .or_else(|| same.first().copied())
}

/// A template's id, if it has one.
pub fn template_id(template: &Value) -> Option<String> {
    template
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// A template's name for people.
pub fn template_name(template: &Value) -> String {
    template
        .get("displayName")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Whether a template's servers share one install.
pub fn template_shared(template: &Value) -> bool {
    template.get("sharedInstall").and_then(Value::as_bool) == Some(true)
}

/// The port keys of a template, in template order (`port`, `queryPort`, ...).
pub fn template_port_keys(template: &Value) -> Vec<String> {
    template
        .get("ports")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|p| p.get("key").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The default value of a template's port, by key.
pub fn template_port_default(template: &Value, key: &str) -> Option<u16> {
    template
        .get("ports")
        .and_then(Value::as_array)?
        .iter()
        .find(|p| p.get("key").and_then(Value::as_str) == Some(key))
        .and_then(|p| p.get("default"))
        .and_then(Value::as_u64)
        .and_then(|n| u16::try_from(n).ok())
}

/// The top-level option keys of a server's options (Node's `OPTION_DEFAULTS`), in Node's order.
pub const OPTION_KEYS: [&str; 5] = [
    "autoRestart",
    "autoStart",
    "restartWhenUnresponsive",
    "unresponsiveMinutes",
    "backup",
];
/// The keys under a server's `backup` option.
pub const BACKUP_KEYS: [&str; 13] = [
    "paths",
    "mode",
    "keepCount",
    "keepDays",
    "keepDaily",
    "keepWeekly",
    "keepMonthly",
    "keepManual",
    "skipUnchanged",
    "beforeUpdate",
    "format",
    "level",
    "maxTotalBytes",
];

/// Node's `OPTION_DEFAULTS` as a JSON object.
pub fn option_defaults() -> Map<String, Value> {
    match json!({
        "autoRestart": false,
        "autoStart": false,
        "restartWhenUnresponsive": false,
        "unresponsiveMinutes": 10,
        "backup": {
            "paths": null,
            "mode": "auto",
            "keepCount": null,
            "keepDays": null,
            "keepDaily": null,
            "keepWeekly": null,
            "keepMonthly": null,
            "keepManual": null,
            "skipUnchanged": null,
            "beforeUpdate": null,
            "format": null,
            "level": null,
            "maxTotalBytes": null
        }
    }) {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// The record's template id, as the bundle manifest names it (the catalog's `recordGame`).
fn record_game_id(server: &Map<String, Value>) -> Option<String> {
    template_of(server).and_then(template_id)
}

/// The game catalog the bundle code checks manifests against.
pub fn catalog(panel_version: &str) -> Catalog {
    Catalog {
        games: templates()
            .iter()
            .filter_map(|t| {
                Some(GameInfo {
                    id: template_id(t)?,
                    display_name: template_name(t),
                    shared_install: template_shared(t),
                    port_keys: template_port_keys(t),
                })
            })
            .collect(),
        panel_version: panel_version.to_string(),
        record_game: record_game_id,
        option_keys: OPTION_KEYS.iter().map(|k| (*k).to_string()).collect(),
        backup_option_keys: BACKUP_KEYS.iter().map(|k| (*k).to_string()).collect(),
    }
}

/// The panel's version, as the bundle code compares it.
pub fn panel_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The panel's stored options for one server, merged over the defaults (Node's `getOptions`), read from the options file.
pub fn stored_options(data_dir: &Path, server: &str) -> Map<String, Value> {
    let all = match gp_store::atomic::read_json(&crate::ops_routes::config::options_file(data_dir))
    {
        Ok(Some(Value::Object(map))) => map,
        _ => Map::new(),
    };
    let own = all
        .get(server)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut merged = option_defaults();
    for (key, value) in own.iter() {
        if key != "backup" {
            merged.insert(key.clone(), value.clone());
        }
    }
    let mut backup = match merged.get("backup") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    if let Some(Value::Object(extra)) = own.get("backup") {
        for (key, value) in extra {
            backup.insert(key.clone(), value.clone());
        }
    }
    merged.insert("backup".into(), Value::Object(backup));
    merged
}

/// Writes one server's options into the options file, merged over what is there (Node's `setOptions`).
pub fn write_options(
    data_dir: &Path,
    server: &str,
    patch: &Map<String, Value>,
) -> Result<(), String> {
    let path = crate::ops_routes::config::options_file(data_dir);
    let mut all = match gp_store::atomic::read_json(&path) {
        Ok(Some(Value::Object(map))) => map,
        _ => Map::new(),
    };
    let mut current = all
        .get(server)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (key, value) in patch {
        current.insert(key.clone(), value.clone());
    }
    all.insert(server.to_string(), Value::Object(current));
    gp_store::atomic::write_json_atomic(&path, &Value::Object(all)).map_err(|e| e.to_string())
}

/// Removes one server's options from the options file (Node's `forgetOptions`).
pub fn forget_options(data_dir: &Path, server: &str) {
    let path = crate::ops_routes::config::options_file(data_dir);
    if let Ok(Some(Value::Object(mut all))) = gp_store::atomic::read_json(&path) {
        if all.remove(server).is_some() {
            let _ = gp_store::atomic::write_json_atomic(&path, &Value::Object(all));
        }
    }
}

/// The file that holds each server's auto-update toggle (Node's `paths.autoUpdateFile`).
pub fn auto_update_file(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("auto-update-settings.json")
}

/// The folder a stopped server's backup or export is written into, under the panel's temp folder.
pub fn temp_child(prefix: &str) -> PathBuf {
    let mut bytes = [0u8; 6];
    let _ = getrandom::getrandom(&mut bytes);
    let suffix: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    std::env::temp_dir().join(format!("{prefix}{suffix}"))
}

/// The configured servers folder and this PC's SteamCMD, from the panel config (Node's `getConfig().paths`).
pub fn config_paths(bundle: &BundleHost) -> (PathBuf, String) {
    let config = bundle.panel.ops.config.document();
    let servers_root = config
        .pointer("/paths/serversRoot")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map_or_else(|| bundle.data_dir().join("servers"), PathBuf::from);
    let steam = config
        .pointer("/paths/steamCmdPath")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    (servers_root, steam)
}

/// The ports the config holds back for other programs.
pub fn reserved_ports(bundle: &BundleHost) -> Vec<u16> {
    let config = bundle.panel.ops.config.document();
    config
        .pointer("/portAllocation/reservedPorts")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_u64)
                .filter_map(|n| u16::try_from(n).ok())
                .collect()
        })
        .unwrap_or_default()
}
