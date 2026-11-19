//! `GET /api/diagnostics` (ADR-014 item 9): a new admin-only page for support. It has no Node parity route. It answers the
//! versions, which side owns what, the storage figures, free space on the panel's folders, the last run of each background
//! task, and the last crash of each server (read from the end of the activity log).

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use gp_ops::disks::{DiskSpace, SystemDisks};
use gp_ops::util::{iso_from_ms, ms_now};
use serde_json::{json, Value};

use super::config::backup_root;
use super::host::OpsHost;
use super::ops_runtime::TASKS;
use super::storage::{layout, storage_settings};
use crate::routes::{json_response, require_admin, Caller};

/// How much of the end of the activity log is read for the crash list.
const TAIL_BYTES: u64 = 1024 * 1024;

/// The diagnostics route (public listener), merged in when the daemon owns ops.
pub fn routes(host: Arc<OpsHost>) -> Router {
    Router::new()
        .route("/api/diagnostics", get(diagnostics))
        .with_state(host)
}

fn owner(var: &str) -> bool {
    std::env::var(var).as_deref() == Ok("rust")
}

/// Free and total bytes of the drive each folder is on, for the folders the panel writes to.
fn disks(folders: &[(String, PathBuf)]) -> Vec<Value> {
    folders
        .iter()
        .map(|(label, path)| match SystemDisks.space_for(path) {
            Some(space) => json!({
                "label": label,
                "path": path.to_string_lossy(),
                "freeBytes": space.free_bytes,
                "totalBytes": space.total_bytes,
            }),
            None => json!({
                "label": label,
                "path": path.to_string_lossy(),
                "freeBytes": Value::Null,
                "totalBytes": Value::Null,
            }),
        })
        .collect()
}

/// The last `server.crashed` or `server.hung` entry of each server, from the end of the activity log.
fn last_crashes(activity: &Path) -> Vec<Value> {
    let Ok(mut file) = std::fs::File::open(activity) else {
        return Vec::new();
    };
    let Ok(size) = file.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    let start = size.saturating_sub(TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    // The cut may split a character, so bytes that are not UTF-8 become replacement characters (the line is then skipped).
    let text = String::from_utf8_lossy(&bytes);
    // The first line may start in the middle of an entry, so it is skipped when the read did not start at the beginning.
    let body = if start > 0 {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        text.as_ref()
    };
    let mut last: BTreeMap<String, Value> = BTreeMap::new();
    for line in body.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
        if kind != "server.crashed" && kind != "server.hung" {
            continue;
        }
        let Some(server) = entry.get("server").and_then(Value::as_str) else {
            continue;
        };
        last.insert(
            server.to_string(),
            json!({
                "server": server,
                "type": kind,
                "at": entry.get("t").cloned().unwrap_or(Value::Null),
                "message": entry.get("message").cloned().unwrap_or(Value::Null),
            }),
        );
    }
    last.into_values().collect()
}

async fn diagnostics(State(host): State<Arc<OpsHost>>, caller: Caller) -> Response {
    if let Err(refusal) = require_admin(&caller) {
        return refusal;
    }
    let config = host.config.document();
    let settings = storage_settings(&config);
    let layout = layout(&host, &config).await;
    let data_dir = host.content.dirs.data_dir.clone();
    let mut folders = vec![("data".to_string(), data_dir.clone())];
    folders.push((
        "backups".to_string(),
        backup_root(&host.content.dirs, &config),
    ));
    if let Some(root) = layout.servers_root.clone() {
        folders.push(("servers".to_string(), root));
    }

    let runtime = host.runtime.clone();
    let storage_layout = layout.clone();
    let view = tokio::task::spawn_blocking(move || {
        runtime
            .storage
            .snapshot(&storage_layout, &settings, ms_now(), &SystemDisks)
    })
    .await;
    let storage = match view {
        Ok(view) => serde_json::to_value(&view).unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };

    let folder_list = folders.clone();
    let disk_list = tokio::task::spawn_blocking(move || disks(&folder_list))
        .await
        .unwrap_or_default();
    let activity = data_dir.join("state").join("activity.jsonl");
    let crashes = tokio::task::spawn_blocking(move || last_crashes(&activity))
        .await
        .unwrap_or_default();

    let tasks: Vec<Value> = TASKS
        .iter()
        .map(|name| {
            let run = host.runtime.last_run(name);
            json!({
                "name": name,
                "lastRunAt": run.as_ref().map(|(at, _)| iso_from_ms(*at)),
                "lastStatus": run.map(|(_, status)| status),
            })
        })
        .collect();

    json_response(
        200,
        &json!({
            "panel": {"version": env!("CARGO_PKG_VERSION")},
            "owners": {
                "process": owner("GP_PROCESS_OWNER"),
                "content": owner("GP_CONTENT_OWNER"),
                "ops": owner("GP_OPS_OWNER"),
            },
            "dataFolder": data_dir.to_string_lossy(),
            "storage": storage,
            "disks": disk_list,
            "tasks": tasks,
            "crashes": crashes,
        }),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn the_last_crash_of_each_server_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("activity.jsonl");
        std::fs::write(
            &file,
            concat!(
                "{\"t\":\"2026-01-01T00:00:00.000Z\",\"type\":\"server.crashed\",\"server\":\"A\",\"level\":\"error\",\"message\":\"first\"}\n",
                "{\"t\":\"2026-01-02T00:00:00.000Z\",\"type\":\"server.started\",\"server\":\"A\",\"level\":\"info\",\"message\":\"x\"}\n",
                "{\"t\":\"2026-01-03T00:00:00.000Z\",\"type\":\"server.crashed\",\"server\":\"A\",\"level\":\"error\",\"message\":\"second\"}\n",
                "{\"t\":\"2026-01-04T00:00:00.000Z\",\"type\":\"server.hung\",\"server\":\"B\",\"level\":\"warn\",\"message\":\"hung\"}\n",
            ),
        )
        .unwrap();
        let found = last_crashes(&file);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0]["server"], "A");
        assert_eq!(found[0]["message"], "second");
        assert_eq!(found[1]["type"], "server.hung");
    }

    #[test]
    fn a_missing_activity_log_has_no_crashes() {
        assert!(last_crashes(Path::new("no-such-file.jsonl")).is_empty());
    }
}
