//! The background work of the ops owner (ADR-014 item 1): the metrics sampler, the storage scans and the low-disk watch. It holds
//! the history stores the routes read (`OpsRuntime`), and tells them when a server is deleted.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gp_backup::replication::ReplicationEvents;
use gp_ops::disks::{DiskCheck, DiskWatch, LowDisk, SystemDisks};
use gp_ops::metrics::Metrics;
use gp_ops::sampler::{sample_once, SamplerConfig, ServerStat, ServerState, Stats, SystemStats};
use gp_ops::storage::StorageService;
use gp_ops::util::ms_now;
use serde_json::{json, Value};

use super::host::{OpsHost, ServerForget};
use super::storage::{layout, storage_settings};
use crate::content::ContentHost;

/// The background tasks the diagnostics page reports the last run of.
pub const TASKS: [&str; 3] = ["metrics", "storage-scan", "disk-watch"];

/// The first storage scan runs this long after start (Node: 60 s).
const FIRST_SCAN: Duration = Duration::from_secs(60);
/// The first disk check runs this long after start (Node: 30 s).
const FIRST_DISK_CHECK: Duration = Duration::from_secs(30);
/// Between disk checks (Node: 10 minutes).
const DISK_EVERY: Duration = Duration::from_secs(600);
/// The shortest gap between storage scans, whatever the config says.
const MIN_SCAN_GAP: Duration = Duration::from_secs(60);

/// The metrics history, the storage cache and the disk watch, shared by the routes and the background tasks.
pub struct OpsRuntime {
    pub metrics: Arc<Metrics>,
    pub storage: StorageService,
    disks: Mutex<DiskWatch>,
    system: Mutex<Option<sysinfo::System>>,
    runs: Mutex<HashMap<String, (i64, String)>>,
}

impl OpsRuntime {
    /// Opens the stores in a data folder. The storage cache is read now, so the first figures are the last scan's.
    pub fn new(data_dir: &Path) -> OpsRuntime {
        let storage = StorageService::new(data_dir);
        storage.load();
        OpsRuntime {
            metrics: Arc::new(Metrics::new(data_dir)),
            storage,
            disks: Mutex::new(DiskWatch::default()),
            system: Mutex::new(None),
            runs: Mutex::new(HashMap::new()),
        }
    }

    /// When a background task last ran (epoch milliseconds) and how it went.
    pub fn last_run(&self, task: &str) -> Option<(i64, String)> {
        lock(&self.runs).get(task).cloned()
    }

    fn note_run(&self, task: &str, status: &str) {
        lock(&self.runs).insert(task.to_string(), (ms_now(), status.to_string()));
    }

    /// The PC's CPU and memory, as Node's `getSystemStats` reports them. `None` when the lookup fails.
    fn system_stats(&self) -> Option<SystemStats> {
        let mut slot = lock(&self.system);
        if slot.is_none() {
            *slot = sysinfo::System::new().ok();
        }
        let sys = slot.as_mut()?;
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let total = sys.total_memory() as f64;
        if total <= 0.0 {
            return None;
        }
        let used = (total - sys.available_memory() as f64).max(0.0);
        let total_mb = (total / 1_048_576.0).round();
        let used_mb = (used / 1_048_576.0).round();
        Some(SystemStats {
            cpu_percent: f64::from(sys.global_cpu_usage()).round().clamp(0.0, 100.0),
            used_mem_mb: used_mb,
            used_mem_percent: ((used_mb / total_mb) * 1000.0).round() / 10.0,
        })
    }
}

impl OpsRuntime {
    /// The same reading as the Discord status post shows (Node's `latestStats`), with the total memory.
    pub fn dashboard_system(&self) -> Option<gp_integrations::dashboard::SystemStats> {
        let mut slot = lock(&self.system);
        if slot.is_none() {
            *slot = sysinfo::System::new().ok();
        }
        let sys = slot.as_mut()?;
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let total = sys.total_memory() as f64;
        if total <= 0.0 {
            return None;
        }
        let used = (total - sys.available_memory() as f64).max(0.0);
        let total_mb = (total / 1_048_576.0).round();
        let used_mb = (used / 1_048_576.0).round();
        Some(gp_integrations::dashboard::SystemStats {
            used_mem_mb: used_mb,
            total_mem_mb: total_mb,
            used_mem_percent: ((used_mb / total_mb) * 1000.0).round() / 10.0,
            cpu_percent: f64::from(sys.global_cpu_usage()).round().clamp(0.0, 100.0),
        })
    }
}

impl ServerForget for OpsRuntime {
    fn forget_server(&self, name: &str) {
        let metrics = self.metrics.clone();
        let key = format!("server:{name}");
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move { metrics.forget(&key).await });
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// One reading's figures, read before the sample is written (the sampler does no I/O of its own).
struct Snapshot {
    system: Option<SystemStats>,
    servers: Option<Vec<ServerStat>>,
}

impl Stats for Snapshot {
    fn system(&self) -> Option<SystemStats> {
        self.system
    }

    fn servers(&self, _max_age_ms: u64) -> Option<Vec<ServerStat>> {
        self.servers.clone()
    }
}

/// `metrics.enabled` and `metrics.sampleSec`, with Node's defaults.
fn sampler_config(config: &Value) -> SamplerConfig {
    SamplerConfig {
        enabled: config
            .pointer("/metrics/enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        sample_sec: config
            .pointer("/metrics/sampleSec")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 1.0)
            .map_or(30, |v| v as u64),
    }
}

/// Every server's name, from the content store.
async fn server_names(content: &ContentHost) -> Vec<String> {
    content
        .servers
        .all()
        .await
        .iter()
        .filter_map(|s| s.get("name").and_then(Value::as_str).map(str::to_string))
        .collect()
}

/// One sample every `metrics.sampleSec` seconds, while metrics are on.
async fn sampler(host: Arc<OpsHost>) {
    loop {
        let config = sampler_config(&host.config.document());
        tokio::time::sleep(Duration::from_secs(config.sample_sec)).await;
        if !config.enabled {
            continue;
        }
        let mut states = Vec::new();
        let mut stats = Vec::new();
        for name in server_names(&host.content).await {
            let status = host.process.poller.status(&name);
            states.push(ServerState {
                name: name.clone(),
                online: status.as_ref().is_some_and(|s| s.online),
                player_count: status.as_ref().map(|s| s.player_count),
            });
            if let Some(resource) = host.process.poller.resources(&name).await {
                if resource.running {
                    stats.push(ServerStat {
                        name,
                        cpu_percent: Some(resource.cpu_percent),
                        ram_mb: Some(resource.ram_mb as f64),
                    });
                }
            }
        }
        let runtime = host.runtime.clone();
        let system = tokio::task::spawn_blocking(move || runtime.system_stats())
            .await
            .ok()
            .flatten();
        let snapshot = Snapshot {
            system,
            servers: Some(stats),
        };
        let status =
            match sample_once(&host.runtime.metrics, &config, &snapshot, &states, ms_now()).await {
                Ok(()) => "ok".to_string(),
                Err(err) => {
                    tracing::warn!("the metrics sample could not be written: {err}");
                    format!("failed: {err}")
                }
            };
        host.runtime.note_run("metrics", &status);
    }
}

/// A storage scan an hour (the config's `storage.scanIntervalMs`), the first one a minute after start.
async fn storage_scans(host: Arc<OpsHost>) {
    tokio::time::sleep(FIRST_SCAN).await;
    loop {
        let config = host.config.document();
        let settings = storage_settings(&config);
        let folders = layout(&host, &config).await;
        host.runtime.storage.rescan(&folders, &settings).await;
        host.runtime.note_run("storage-scan", "ok");
        let gap = Duration::from_millis(settings.scan_interval_ms).max(MIN_SCAN_GAP);
        tokio::time::sleep(gap).await;
    }
}

/// Checks the drives the panel uses against `notifications.diskLowGB`. Writes a `disk.low` entry for each drive that is low
/// (at most one every six hours per drive) and returns the low drives. Used by the timer and by the check-disks route.
pub async fn run_disk_check(host: &OpsHost) -> Vec<LowDisk> {
    let config = host.config.document();
    let limit = config
        .pointer("/notifications/diskLowGB")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(10.0);
    let mut folders = Vec::new();
    if let Some(root) = config
        .pointer("/paths/serversRoot")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        folders.push(std::path::PathBuf::from(root));
    }
    folders.push(host.config.root());
    folders.push(host.content.dirs.data_dir.clone());

    let runtime = host.runtime.clone();
    let check: DiskCheck = tokio::task::spawn_blocking(move || {
        lock(&runtime.disks).check(&folders, limit, &SystemDisks, ms_now())
    })
    .await
    .unwrap_or_default();
    for event in &check.events {
        host.events.activity(
            event.kind,
            event.level,
            None,
            &event.message,
            json!({"drive": event.drive, "freeBytes": event.free_bytes}),
        );
    }
    check.low
}

/// The disk check: once 30 s after start, then every ten minutes.
async fn disk_watch(host: Arc<OpsHost>) {
    tokio::time::sleep(FIRST_DISK_CHECK).await;
    loop {
        run_disk_check(&host).await;
        host.runtime.note_run("disk-watch", "ok");
        tokio::time::sleep(DISK_EVERY).await;
    }
}

/// Starts the metrics sampler, the storage scans and the disk watch, and makes the runtime the one that hears about deleted
/// servers. Called from `OpsHost::spawn_background`.
pub fn start_ops_tasks(host: &Arc<OpsHost>) {
    let forget: Arc<dyn ServerForget> = host.runtime.clone();
    let _ = host.ops.set(forget);
    // The sampler holds the stats trait object across its awaits, which is not Send: it runs on its own thread.
    let handle = tokio::runtime::Handle::current();
    let sampling = host.clone();
    let _ = std::thread::Builder::new()
        .name("ops-sampler".into())
        .spawn(move || handle.block_on(sampler(sampling)));
    tokio::spawn(storage_scans(host.clone()));
    tokio::spawn(disk_watch(host.clone()));
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn the_sampler_reads_node_defaults() {
        let config = sampler_config(&json!({}));
        assert!(config.enabled);
        assert_eq!(config.sample_sec, 30);
        let off = sampler_config(&json!({"metrics": {"enabled": false, "sampleSec": 5}}));
        assert!(!off.enabled);
        assert_eq!(off.sample_sec, 5);
    }

    #[test]
    fn a_task_records_its_last_run() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = OpsRuntime::new(dir.path());
        assert!(runtime.last_run("metrics").is_none());
        runtime.note_run("metrics", "ok");
        let (at, status) = runtime.last_run("metrics").unwrap();
        assert!(at > 0);
        assert_eq!(status, "ok");
    }
}
