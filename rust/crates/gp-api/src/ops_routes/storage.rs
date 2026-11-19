//! The storage figures and the low-disk check (Node's `routes/dashboard.js` `GET /storage`, `routes/settings.js` storage rescan and
//! `notifications/check-disks`, and `services/storageService.js`). Admin only, as Node.

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::State;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use gp_ops::disks::SystemDisks;
use gp_ops::storage::{Enforce, ServerFolders, StorageLayout, StorageSettings};
use gp_ops::util::ms_now;
use serde_json::{json, Value};

use super::host::OpsHost;
use super::ops_runtime::run_disk_check;
use crate::routes::{error_response, json_response, require_admin, Caller};

/// The storage routes (public listener), merged in when the daemon owns ops.
pub fn routes(host: Arc<OpsHost>) -> Router {
    Router::new()
        .route("/api/storage", get(get_storage))
        .route("/api/settings/storage/rescan", post(rescan))
        .route("/api/settings/notifications/check-disks", post(check_disks))
        .with_state(host)
}

/// The `storage` section of `config.json` as the scan reads it, with Node's defaults.
pub(crate) fn storage_settings(config: &Value) -> StorageSettings {
    let whole = |key: &str, default: u64| {
        config
            .pointer(key)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map_or(default, |v| v as u64)
    };
    let enforce = match config.pointer("/storage/enforce").and_then(Value::as_str) {
        Some("off") => Enforce::Off,
        Some("block") => Enforce::Block,
        _ => Enforce::Warn,
    };
    StorageSettings {
        quota_bytes: whole("/storage/quotaBytes", 0),
        enforce,
        scan_interval_ms: whole("/storage/scanIntervalMs", 3_600_000),
        scan_concurrency: whole("/storage/scanConcurrency", 2).clamp(1, 8) as u32,
    }
}

fn folder(value: &Value, key: &str) -> Option<PathBuf> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Every folder the storage scan measures: the data folder, the servers folder and each server's folders.
pub(crate) async fn layout(host: &OpsHost, config: &Value) -> StorageLayout {
    let servers_root = config
        .pointer("/paths/serversRoot")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let servers = host
        .content
        .servers
        .all()
        .await
        .iter()
        .map(|entry| ServerFolders {
            install_dir: folder(entry, "installDir"),
            start_script_path: folder(entry, "startScriptPath"),
            working_dir: folder(entry, "workingDir"),
        })
        .collect();
    StorageLayout {
        data_dir: host.content.dirs.data_dir.clone(),
        servers_root,
        servers,
    }
}

async fn get_storage(State(host): State<Arc<OpsHost>>, caller: Caller) -> Response {
    if let Err(refusal) = require_admin(&caller) {
        return refusal;
    }
    let config = host.config.document();
    let settings = storage_settings(&config);
    let layout = layout(&host, &config).await;
    let runtime = host.runtime.clone();
    let view = tokio::task::spawn_blocking(move || {
        runtime
            .storage
            .snapshot(&layout, &settings, ms_now(), &SystemDisks)
    })
    .await;
    match view {
        Ok(view) => json_response(200, &serde_json::to_value(&view).unwrap_or(Value::Null)),
        Err(_) => error_response(500, "Reading the storage figures failed.", None),
    }
}

/// Starts a scan and answers at once: a full walk takes a while, and the dashboard reads the cached figure.
async fn rescan(State(host): State<Arc<OpsHost>>, caller: Caller) -> Response {
    if let Err(refusal) = require_admin(&caller) {
        return refusal;
    }
    let config = host.config.document();
    let settings = storage_settings(&config);
    let layout = layout(&host, &config).await;
    let runtime = host.runtime.clone();
    tokio::spawn(async move {
        runtime.storage.rescan(&layout, &settings).await;
    });
    json_response(202, &json!({ "started": true }))
}

/// Looks at the drives now and returns the low ones (Node's `checkDisks`).
async fn check_disks(State(host): State<Arc<OpsHost>>, caller: Caller) -> Response {
    if let Err(refusal) = require_admin(&caller) {
        return refusal;
    }
    let low = run_disk_check(&host).await;
    json_response(200, &json!({ "low": low }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn storage_settings_take_node_defaults() {
        let settings = storage_settings(&json!({}));
        assert_eq!(settings.quota_bytes, 0);
        assert_eq!(settings.enforce, Enforce::Warn);
        assert_eq!(settings.scan_interval_ms, 3_600_000);
        assert_eq!(settings.scan_concurrency, 2);
    }

    #[test]
    fn storage_settings_read_the_config_and_clamp_concurrency() {
        let settings = storage_settings(&json!({
            "storage": {"quotaBytes": 1000, "enforce": "block", "scanConcurrency": 99}
        }));
        assert_eq!(settings.quota_bytes, 1000);
        assert_eq!(settings.enforce, Enforce::Block);
        assert_eq!(settings.scan_concurrency, 8);
    }
}
