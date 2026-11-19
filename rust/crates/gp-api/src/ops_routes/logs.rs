//! The log routes under `/api/server/:serverName/logs` (Node's `routes/operations.js` and `services/logService.js`). A caller
//! never names a path: the sources are worked out from the server's entry and its game pack, and a log is found by the id the
//! listing gave it. Reads run on a blocking thread, since they touch the disk.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::{Path as AxumPath, RawQuery, State};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use gp_ops::logs::{list_logs, read_log, search_log, LogSource, ReadOptions};
use gp_process::logs::server_log_path;
use serde_json::{json, Value};

use super::backups::gate;
use super::host::OpsHost;
use crate::routes::{error_response, json_response, Caller};

/// How many hits a search returns (Node's `searchLog` default).
const SEARCH_HITS: usize = 300;
/// The lines a read returns when the caller asks for none (Node's `Number(req.query.lines) || 300`).
const DEFAULT_LINES: f64 = 300.0;
/// The most lines one read returns.
const MAX_LINES: f64 = 2000.0;

/// The log routes (public listener), merged in when the daemon owns ops.
pub fn routes(host: Arc<OpsHost>) -> Router {
    Router::new()
        .route("/api/server/{serverName}/logs", get(list))
        .route("/api/server/{serverName}/logs/{id}", get(read_one))
        .with_state(host)
}

/// Where a game writes its logs: a folder of logs or one file, under the install folder or the working folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackLog {
    /// `dir` (the newest logs in the folder) when true, else one file.
    pub dir: bool,
    /// Under the working folder (`workingDir`, else the install folder) when true, else under the install folder.
    pub working: bool,
    /// The path under that folder.
    pub rel: String,
    pub label: String,
}

/// The `log` blocks of a pack document, as Node's `logsFromPack` reads them.
pub fn pack_logs(value: &Value) -> Vec<PackLog> {
    let layout = value
        .pointer("/install/layout_root")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some(items) = value.get("log").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let path = item.get("path")?.as_str()?;
            let rel = if layout.is_empty() {
                path.to_string()
            } else {
                format!("{layout}/{path}")
            };
            Some(PackLog {
                dir: item.get("kind").and_then(Value::as_str) != Some("file"),
                working: false,
                rel,
                label: item
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            })
        })
        .collect()
}

/// The sources of a server's logs: its captured output, then the game's own folders and files.
pub(crate) async fn sources(host: &OpsHost, name: &str) -> Vec<LogSource> {
    let Some(entry) = host.content.servers.get(name).await else {
        return Vec::new();
    };
    let mut found = vec![LogSource::File {
        label: "Output captured by the panel".into(),
        path: server_log_path(&host.process.engine.logs_dir, name),
    }];
    let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
    let folder = |key: &str| {
        entry
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    let install = folder("installDir");
    // Node: a pack's own log blocks when it has any, else the built-in table for the game (`LOG_TEMPLATES`).
    let mut specs = host.packs.logs(kind);
    if specs.is_empty() {
        specs = static_logs(kind);
    }
    for log in specs {
        // The working folder is the install folder when the server has none (`workingDir || installDir`).
        let base = if log.working {
            folder("workingDir").or_else(|| install.clone())
        } else {
            install.clone()
        };
        if let Some(root) = base {
            found.push(source_of(&root, &log));
        }
    }
    found
}

/// The log locations of the games Node still lists from its own table (`src/server/data/logTemplates.js`, and the legacy
/// Terraria module). A pack's own `[[log]]` blocks take their place when the pack has any.
pub fn static_logs(kind: &str) -> Vec<PackLog> {
    let one = |dir: bool, working: bool, rel: &str, label: &str| PackLog {
        dir,
        working,
        rel: rel.to_string(),
        label: label.to_string(),
    };
    match kind {
        "conan" => vec![one(true, true, "ConanSandbox/Saved/Logs", "Game log")],
        // Valheim prints to its console; the start script sends it to this file (-logFile).
        "valheim" => vec![one(false, true, "valheim_server.log", "Server log")],
        "ark-asa" => vec![one(true, true, "ShooterGame/Saved/Logs", "Game log")],
        "ark-ase" => vec![one(true, true, "../../Saved/Logs", "Game log")],
        "enshrouded" => vec![one(true, true, "logs", "Server log")],
        "dragonwilds" => vec![one(true, true, "RSDragonwilds/Saved/Logs", "Game log")],
        "windrose" => vec![one(true, true, "R5/Saved/Logs", "Game log")],
        "subsistence" => vec![
            one(true, false, "UDKGame/Logs", "Game log"),
            one(
                true,
                false,
                "steamapps/common/Subsistence Dedicated Server/UDKGame/Logs",
                "Game log",
            ),
        ],
        "rust" => vec![one(false, true, "rustserver.log", "Server log")],
        "satisfactory" => vec![one(true, true, "FactoryGame/Saved/Logs", "Game log")],
        "corekeeper" => vec![one(false, true, "CoreKeeperServerLog.txt", "Server log")],
        "sotf" => vec![one(true, true, "userdata/logs", "Server log")],
        "vrising" => vec![one(false, true, "logs/VRisingServer.log", "Server log")],
        "zomboid" => vec![one(true, true, "zomboid/Logs", "Game log")],
        "7days" => vec![one(false, true, "output_log.txt", "Server log")],
        "minecraft-modpack" => vec![
            one(false, true, "logs/latest.log", "Server log"),
            one(true, true, "crash-reports", "Crash reports"),
        ],
        "terraria" => vec![one(true, true, "tModLoader-Logs", "Server logs")],
        _ => Vec::new(),
    }
}

fn source_of(root: &Path, log: &PackLog) -> LogSource {
    let path = root.join(&log.rel);
    if log.dir {
        LogSource::Folder {
            label: log.label.clone(),
            dir: path,
        }
    } else {
        LogSource::File {
            label: log.label.clone(),
            path,
        }
    }
}

/// The query string as a map of decoded values. A key sent twice keeps its last value.
pub(crate) fn query_map(raw: Option<&str>) -> HashMap<String, String> {
    raw.unwrap_or("")
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(name), percent_decode(value))
        })
        .collect()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len()
                && hex(bytes[i + 1]).is_some()
                && hex(bytes[i + 2]).is_some() =>
            {
                let value = hex(bytes[i + 1]).unwrap_or(0) * 16 + hex(bytes[i + 2]).unwrap_or(0);
                out.push(value as u8);
                i += 3;
                continue;
            }
            other => out.push(other),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Node's `Number(text)` for a query value: blank is 0, a bad number is NaN.
fn js_number(text: &str) -> f64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    trimmed.parse::<f64>().unwrap_or(f64::NAN)
}

async fn list(
    State(host): State<Arc<OpsHost>>,
    AxumPath(server): AxumPath<String>,
    caller: Caller,
) -> Response {
    let access = match gate(&host, &caller, &server, "server.logs").await {
        Ok(access) => access,
        Err(refusal) => return refusal,
    };
    let found = sources(&host, &access.name).await;
    match tokio::task::spawn_blocking(move || list_logs(&found)).await {
        Ok(entries) => {
            let items: Vec<Value> = entries
                .iter()
                .filter_map(|e| serde_json::to_value(e).ok())
                .collect();
            json_response(200, &Value::Array(items))
        }
        Err(_) => error_response(500, "Couldn't read that log.", None),
    }
}

async fn read_one(
    State(host): State<Arc<OpsHost>>,
    AxumPath((server, id)): AxumPath<(String, String)>,
    RawQuery(raw): RawQuery,
    caller: Caller,
) -> Response {
    let query = query_map(raw.as_deref());
    let access = match gate(&host, &caller, &server, "server.logs").await {
        Ok(access) => access,
        Err(refusal) => return refusal,
    };
    // Anything that looks like a password is masked unless the caller is an admin.
    let redact = access.identity.role != "admin";
    let found = sources(&host, &access.name).await;
    let search = query
        .get("search")
        .map(|s| s.trim().to_string())
        .unwrap_or_default();

    if !search.is_empty() {
        let result = tokio::task::spawn_blocking(move || {
            search_log(&found, &id, &search, SEARCH_HITS, redact)
        })
        .await;
        return match result {
            Ok(Ok(Some(hits))) => json_response(
                200,
                &json!({
                    "lines": hits.lines,
                    "searchedBytes": hits.searched_bytes,
                    "partial": hits.partial,
                    "name": hits.name,
                }),
            ),
            Ok(Ok(None)) => error_response(404, "No such log.", None),
            _ => error_response(500, "Couldn't read that log.", None),
        };
    }

    let lines_raw = query.get("lines").map(|t| js_number(t)).unwrap_or(f64::NAN);
    let lines = if lines_raw.is_nan() || lines_raw == 0.0 {
        DEFAULT_LINES
    } else {
        lines_raw
    };
    let lines = lines.clamp(1.0, MAX_LINES) as usize;
    // Node reads a range only for a finite offset of 0 or more; anything else reads the tail.
    let since = query
        .get("since")
        .map(|t| js_number(t))
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v as u64);
    let options = ReadOptions {
        lines,
        since,
        redact,
    };
    let result = tokio::task::spawn_blocking(move || read_log(&found, &id, &options)).await;
    match result {
        Ok(Ok(Some(read))) => {
            json_response(200, &serde_json::to_value(&read).unwrap_or(Value::Null))
        }
        Ok(Ok(None)) => error_response(404, "No such log.", None),
        _ => error_response(500, "Couldn't read that log.", None),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn pack_logs_apply_the_layout_folder() {
        let pack = json!({
            "install": {"layout_root": "game"},
            "log": [
                {"kind": "dir", "path": "AbioticFactor/Saved/Logs", "label": "Game log"},
                {"kind": "file", "path": "server.log"}
            ]
        });
        let logs = pack_logs(&pack);
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].rel, "game/AbioticFactor/Saved/Logs");
        assert!(logs[0].dir);
        assert!(!logs[1].dir);
        assert_eq!(logs[1].label, "");
    }

    #[test]
    fn a_pack_without_logs_has_none() {
        assert!(pack_logs(&json!({"game": {}})).is_empty());
    }

    #[test]
    fn query_numbers_read_like_javascript() {
        assert_eq!(js_number(""), 0.0);
        assert_eq!(js_number(" 12 "), 12.0);
        assert!(js_number("abc").is_nan());
    }
}
