//! Disk usage of the folders the panel manages (Node's storageService.js and workers/dirSizeWorker.js).
//!
//! A scan walks each root (no symlinks, no junctions, at most 2,000,000 entries), then keeps the
//! figures in `cache/storage-usage.json`. A snapshot adds live volume figures and the quota.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::disks::{drive_of, DiskSpace};
use crate::error::OpsError;
use crate::util::{iso_now, parse_iso_ms};

/// Entries counted before a root is marked partial.
pub const MAX_ENTRIES: u64 = 2_000_000;
const SCHEMA_VERSION: u32 = 1;
/// Node compares paths without regard to case, always. The block asks for Windows only: on Linux,
/// case matters for nesting.
const CASE_FOLD: bool = cfg!(windows);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Enforce {
    Off,
    Warn,
    Block,
}

/// The storage settings the scan and the checks read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageSettings {
    pub quota_bytes: u64,
    pub enforce: Enforce,
    pub scan_interval_ms: u64,
    pub scan_concurrency: u32,
}

/// The folders of one server. Empty paths must be passed as `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerFolders {
    pub install_dir: Option<PathBuf>,
    pub start_script_path: Option<PathBuf>,
    pub working_dir: Option<PathBuf>,
}

/// Everything the roots depend on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StorageLayout {
    pub data_dir: PathBuf,
    pub servers_root: Option<PathBuf>,
    pub servers: Vec<ServerFolders>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Totals {
    pub bytes: u64,
    pub files: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RootUsage {
    pub path: String,
    pub bytes: u64,
    pub files: u64,
    pub partial: bool,
    pub duration_ms: u64,
    pub scanned_at: String,
    pub error: Option<String>,
}

impl RootUsage {
    fn failed(path: &Path, error: &str) -> Self {
        Self {
            path: path.to_string_lossy().into_owned(),
            bytes: 0,
            files: 0,
            partial: false,
            duration_ms: 0,
            scanned_at: iso_now(),
            error: Some(error.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Volume {
    pub root: String,
    pub free_bytes: u64,
    pub total_bytes: u64,
}

/// The cache file, in Node's key order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StorageCache {
    pub schema_version: u32,
    pub totals: Totals,
    pub roots: Vec<RootUsage>,
    pub folders: Vec<RootUsage>,
    pub volumes: Vec<Volume>,
    pub scanned_at: Option<String>,
    pub status: String,
    pub error: Option<String>,
}

impl Default for StorageCache {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            totals: Totals::default(),
            roots: Vec::new(),
            folders: Vec::new(),
            volumes: Vec::new(),
            scanned_at: None,
            status: "idle".to_string(),
            error: None,
        }
    }
}

/// What the storage route answers, in Node's key order.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageView {
    pub schema_version: u32,
    pub totals: Totals,
    pub roots: Vec<RootUsage>,
    pub folders: Vec<RootUsage>,
    pub volumes: Vec<Volume>,
    pub scanned_at: Option<String>,
    pub status: String,
    pub error: Option<String>,
    pub quota_bytes: u64,
    pub enforce: Enforce,
    pub used_ratio: Option<f64>,
    pub stale: bool,
}

/// Lexical clean-up of a path: trailing separators go, as Node's `normalise` does.
fn normalise(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let trimmed = text.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        PathBuf::from(text.as_ref())
    } else {
        PathBuf::from(trimmed)
    }
}

fn fold(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if CASE_FOLD {
        PathBuf::from(text.to_lowercase())
    } else {
        PathBuf::from(text.as_ref())
    }
}

/// True when `child` is `parent` or inside it.
fn is_within(child: &Path, parent: &Path) -> bool {
    fold(child).starts_with(fold(parent))
}

/// True when `child` is strictly inside `parent`.
fn is_inside(child: &Path, parent: &Path) -> bool {
    fold(child) != fold(parent) && is_within(child, parent)
}

/// The folder a server lives in: its install folder, else the one its start script is in, else its working folder.
pub fn folder_of(server: &ServerFolders) -> Option<PathBuf> {
    if let Some(install) = &server.install_dir {
        return Some(normalise(install));
    }
    if let Some(script) = &server.start_script_path {
        if let Some(parent) = script.parent() {
            return Some(normalise(parent));
        }
    }
    server.working_dir.as_ref().map(|w| normalise(w))
}

fn push_unique(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.contains(&path) {
        list.push(path);
    }
}

/// Every folder worth measuring: the data folder, the servers root, each server's install and working
/// folders. Anything inside another root is dropped, so a shared install is counted once. Sorted by length.
pub fn roots(layout: &StorageLayout) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    push_unique(&mut candidates, normalise(&layout.data_dir));
    if let Some(servers_root) = &layout.servers_root {
        push_unique(&mut candidates, normalise(servers_root));
    }
    for server in &layout.servers {
        for path in [server.install_dir.as_ref(), server.working_dir.as_ref()]
            .into_iter()
            .flatten()
        {
            push_unique(&mut candidates, normalise(path));
        }
    }
    candidates.sort_by_key(|p| p.to_string_lossy().encode_utf16().count());
    let mut kept: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        if !kept.iter().any(|root| is_within(&candidate, root)) {
            kept.push(candidate);
        }
    }
    kept
}

/// Server folders that sit inside a measured root get their own figure for the per-server list.
fn nested_folders(layout: &StorageLayout, results: &[RootUsage]) -> Vec<PathBuf> {
    let mut nested: Vec<PathBuf> = Vec::new();
    for folder in layout.servers.iter().filter_map(folder_of) {
        let inside = results
            .iter()
            .any(|r| is_inside(&folder, Path::new(&r.path)));
        if inside && !nested.iter().any(|n| fold(n) == fold(&folder)) {
            nested.push(folder);
        }
    }
    nested
}

/// Counts of one walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Walk {
    pub bytes: u64,
    pub files: u64,
    pub partial: bool,
}

#[cfg(windows)]
fn is_junction(entry: &fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    entry
        .metadata()
        .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

#[cfg(not(windows))]
fn is_junction(_entry: &fs::DirEntry) -> bool {
    false
}

/// Adds up the files under `root`. Symlinks and junctions are not followed, unreadable entries are
/// skipped, and the walk stops once `max_entries` entries have been seen.
pub fn walk(root: &Path, max_entries: u64) -> Walk {
    let mut result = Walk {
        bytes: 0,
        files: 0,
        partial: false,
    };
    let mut entries: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    'dirs: while let Some(dir) = stack.pop() {
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read {
            let Ok(entry) = entry else {
                continue;
            };
            entries += 1;
            if entries > max_entries {
                result.partial = true;
                break 'dirs;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                if !is_junction(&entry) {
                    stack.push(entry.path());
                }
            } else if kind.is_file() {
                if let Ok(meta) = entry.metadata() {
                    result.bytes += meta.len();
                    result.files += 1;
                }
            }
        }
    }
    result
}

/// Measures one root with a given entry cap (tests use a small cap).
pub fn measure_with_cap(root: &Path, max_entries: u64) -> RootUsage {
    let started = Instant::now();
    let counted = walk(root, max_entries);
    RootUsage {
        path: root.to_string_lossy().into_owned(),
        bytes: counted.bytes,
        files: counted.files,
        partial: counted.partial,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        scanned_at: iso_now(),
        error: None,
    }
}

pub fn measure(root: &Path) -> RootUsage {
    measure_with_cap(root, MAX_ENTRIES)
}

/// Measures paths in batches of `limit`, each on a blocking thread.
async fn measure_all(paths: &[PathBuf], limit: usize) -> Vec<RootUsage> {
    let mut out = Vec::with_capacity(paths.len());
    for chunk in paths.chunks(limit.max(1)) {
        let handles: Vec<_> = chunk
            .iter()
            .map(|path| {
                let owned = path.clone();
                (
                    path.clone(),
                    tokio::task::spawn_blocking(move || measure(&owned)),
                )
            })
            .collect();
        for (path, handle) in handles {
            match handle.await {
                Ok(usage) => out.push(usage),
                Err(_) => out.push(RootUsage::failed(
                    &path,
                    "The disk-usage scan stopped before it finished. It will try again at the next scan.",
                )),
            }
        }
    }
    out
}

/// Free space of the drives the roots sit on, one entry per drive (drives that are not ready are left out).
fn volumes(layout: &StorageLayout, disks: &dyn DiskSpace) -> Vec<Volume> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out = Vec::new();
    for root in roots(layout) {
        let drive = drive_of(&root);
        if drive.as_os_str().is_empty() || seen.contains(&drive) {
            continue;
        }
        let Some(space) = disks.space_for(&drive) else {
            continue;
        };
        seen.push(drive.clone());
        out.push(Volume {
            root: drive.to_string_lossy().into_owned(),
            free_bytes: space.free_bytes,
            total_bytes: space.total_bytes,
        });
    }
    out
}

struct ScanGuard<'a>(&'a AtomicBool);

impl Drop for ScanGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// The cache and the scan guard. One per process.
pub struct StorageService {
    cache_path: PathBuf,
    state: Mutex<StorageCache>,
    scanning: AtomicBool,
}

impl StorageService {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            cache_path: data_dir.join("cache").join("storage-usage.json"),
            state: Mutex::new(StorageCache::default()),
            scanning: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> MutexGuard<'_, StorageCache> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Loads the cache file. A missing or bad file leaves the empty state. Status is idle after a load.
    pub fn load(&self) {
        let stored = fs::read(&self.cache_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<StorageCache>(&bytes).ok());
        if let Some(mut cache) = stored {
            cache.status = "idle".to_string();
            *self.lock() = cache;
        }
    }

    /// Scans every root and the nested server folders, then writes the cache. Returns at once when a
    /// scan is already running.
    pub async fn rescan(&self, layout: &StorageLayout, settings: &StorageSettings) {
        if self
            .scanning
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let _guard = ScanGuard(&self.scanning);
        self.lock().status = "scanning".to_string();

        let limit = settings.scan_concurrency.max(1) as usize;
        let results = measure_all(&roots(layout), limit).await;
        let folders_to_measure = nested_folders(layout, &results);
        let folders = measure_all(&folders_to_measure, limit).await;

        let totals = Totals {
            bytes: results.iter().map(|r| r.bytes).sum(),
            files: results.iter().map(|r| r.files).sum(),
        };
        let next = StorageCache {
            schema_version: SCHEMA_VERSION,
            totals,
            roots: results,
            folders,
            volumes: Vec::new(),
            scanned_at: Some(iso_now()),
            status: "idle".to_string(),
            error: None,
        };
        *self.lock() = next.clone();

        let written = serde_json::to_value(&next)
            .map_err(|e| e.to_string())
            .and_then(|value| {
                gp_store::atomic::write_json_atomic(&self.cache_path, &value)
                    .map_err(|e| e.to_string())
            });
        if let Err(message) = written {
            let mut state = self.lock();
            state.status = "error".to_string();
            state.error = Some(message);
        }
    }

    /// The figures plus live volumes, the quota, and whether the scan is stale.
    pub fn snapshot(
        &self,
        layout: &StorageLayout,
        settings: &StorageSettings,
        now_ms: i64,
        disks: &dyn DiskSpace,
    ) -> StorageView {
        let cache = self.lock().clone();
        let stale = match cache.scanned_at.as_deref().and_then(parse_iso_ms) {
            None => true,
            Some(scanned) => (now_ms - scanned) as f64 > settings.scan_interval_ms as f64 * 1.5,
        };
        let used_ratio = (settings.quota_bytes > 0)
            .then(|| cache.totals.bytes as f64 / settings.quota_bytes as f64);
        StorageView {
            schema_version: cache.schema_version,
            totals: cache.totals,
            roots: cache.roots,
            folders: cache.folders,
            volumes: volumes(layout, disks),
            scanned_at: cache.scanned_at,
            status: cache.status,
            error: cache.error,
            quota_bytes: settings.quota_bytes,
            enforce: settings.enforce,
            used_ratio,
            stale,
        }
    }
}

/// Refuses an install that would not fit. `free_bytes` is the free space of the target drive (None when
/// unknown, which skips the free-space rule). Free space is always checked. The quota only blocks in
/// `block` mode, and only with fresh data where no root is partial.
pub fn assert_storage_headroom(
    view: &StorageView,
    estimated: u64,
    free_bytes: Option<u64>,
) -> Result<(), OpsError> {
    if let Some(free) = free_bytes {
        if estimated > 0 && (free as f64) < (estimated as f64) * 1.2 {
            return Err(OpsError::new(
                "disk_full",
                format!(
                    "Not enough free disk space: about {} needed, {} free.",
                    format_bytes(estimated),
                    format_bytes(free)
                ),
            ));
        }
    }
    if view.enforce != Enforce::Block || view.quota_bytes == 0 {
        return Ok(());
    }
    if view.stale || view.roots.iter().any(|r| r.partial) {
        return Ok(());
    }
    if view.totals.bytes + estimated > view.quota_bytes {
        return Err(OpsError::new(
            "storage_quota_exceeded",
            format!(
                "This would exceed your storage limit of {} (currently using {}).",
                format_bytes(view.quota_bytes),
                format_bytes(view.totals.bytes)
            ),
        ));
    }
    Ok(())
}

/// Node's `formatBytes`: B, KB, MB, GB, TB with one decimal above bytes.
pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let index = (((bytes as f64).ln() / 1024f64.ln()).floor() as usize).min(UNITS.len() - 1);
    let value = bytes as f64 / 1024f64.powi(index as i32);
    if index == 0 {
        format!("{value:.0} B")
    } else {
        format!("{value:.1} {}", UNITS[index])
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::disks::{FakeDisks, Space};
    use crate::util::{iso_from_ms, ms_now};

    fn layout(data: &Path) -> StorageLayout {
        StorageLayout {
            data_dir: data.to_path_buf(),
            servers_root: None,
            servers: Vec::new(),
        }
    }

    fn settings(quota: u64, enforce: Enforce) -> StorageSettings {
        StorageSettings {
            quota_bytes: quota,
            enforce,
            scan_interval_ms: 3_600_000,
            scan_concurrency: 2,
        }
    }

    fn fresh_view(enforce: Enforce, quota: u64, bytes: u64) -> StorageView {
        StorageView {
            schema_version: 1,
            totals: Totals { bytes, files: 1 },
            roots: Vec::new(),
            folders: Vec::new(),
            volumes: Vec::new(),
            scanned_at: Some(iso_now()),
            status: "idle".to_string(),
            error: None,
            quota_bytes: quota,
            enforce,
            used_ratio: None,
            stale: false,
        }
    }

    #[test]
    fn roots_drop_nested_and_duplicate_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let servers = data.join("servers");
        let ark = servers.join("ark");
        let layout = StorageLayout {
            data_dir: data.clone(),
            servers_root: Some(servers.clone()),
            servers: vec![ServerFolders {
                install_dir: Some(ark.clone()),
                start_script_path: None,
                working_dir: Some(ark.clone()),
            }],
        };
        assert_eq!(roots(&layout), vec![data.clone()]);

        let outside = tmp.path().join("games").join("rust");
        let layout = StorageLayout {
            data_dir: data.clone(),
            servers_root: None,
            servers: vec![ServerFolders {
                install_dir: Some(outside.clone()),
                start_script_path: None,
                working_dir: None,
            }],
        };
        assert_eq!(roots(&layout), vec![data, outside]);
    }

    #[test]
    fn folder_of_prefers_install_then_script_then_working() {
        let base = PathBuf::from("base");
        let script = ServerFolders {
            install_dir: None,
            start_script_path: Some(base.join("x").join("start.bat")),
            working_dir: Some(base.join("w")),
        };
        assert_eq!(folder_of(&script), Some(base.join("x")));
        let working = ServerFolders {
            working_dir: Some(base.join("w")),
            ..ServerFolders::default()
        };
        assert_eq!(folder_of(&working), Some(base.join("w")));
        assert_eq!(folder_of(&ServerFolders::default()), None);
    }

    #[test]
    fn nested_server_folders_are_measured_on_their_own() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let inner = data.join("servers").join("ark");
        let layout = StorageLayout {
            data_dir: data.clone(),
            servers_root: None,
            servers: vec![ServerFolders {
                install_dir: Some(inner.clone()),
                ..ServerFolders::default()
            }],
        };
        let results = vec![measure_with_cap(&data, 10)];
        assert_eq!(nested_folders(&layout, &results), vec![inner]);
        let own = StorageLayout {
            data_dir: data.clone(),
            servers_root: None,
            servers: vec![ServerFolders {
                install_dir: Some(data.clone()),
                ..ServerFolders::default()
            }],
        };
        assert!(
            nested_folders(&own, &results).is_empty(),
            "a folder equal to a root is not nested"
        );
    }

    #[test]
    fn walk_adds_up_bytes_and_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("a").join("b")).unwrap();
        fs::write(root.join("one.bin"), vec![0u8; 100]).unwrap();
        fs::write(root.join("a").join("two.bin"), vec![0u8; 250]).unwrap();
        fs::write(root.join("a").join("b").join("three.bin"), vec![0u8; 50]).unwrap();
        let counted = walk(root, MAX_ENTRIES);
        assert_eq!(
            counted,
            Walk {
                bytes: 400,
                files: 3,
                partial: false
            }
        );
    }

    #[test]
    fn walk_stops_at_the_entry_cap_and_marks_partial() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..5 {
            fs::write(tmp.path().join(format!("f{i}")), b"x").unwrap();
        }
        let counted = walk(tmp.path(), 3);
        assert!(counted.partial);
        assert_eq!(
            counted.files, 3,
            "the first three entries count; the fourth stops the walk"
        );
    }

    #[test]
    fn walk_does_not_follow_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("big.bin"), vec![0u8; 1000]).unwrap();
        let root = tmp.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("small.bin"), vec![0u8; 10]).unwrap();
        let link = root.join("link");
        if make_dir_link(&target, &link) {
            let counted = walk(&root, MAX_ENTRIES);
            assert_eq!(counted.bytes, 10, "the linked folder is not counted");
            assert_eq!(counted.files, 1);
        } else {
            eprintln!("skipped: this account cannot create directory links");
        }
    }

    #[cfg(unix)]
    fn make_dir_link(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    #[cfg(windows)]
    fn make_dir_link(target: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    }

    #[test]
    fn stale_is_true_without_a_scan_and_after_one_and_a_half_intervals() {
        let tmp = tempfile::tempdir().unwrap();
        let service = StorageService::new(tmp.path());
        let disks = FakeDisks(Vec::new());
        let lay = layout(tmp.path());
        let now = ms_now();
        assert!(
            service
                .snapshot(&lay, &settings(0, Enforce::Warn), now, &disks)
                .stale
        );
        *service.lock() = StorageCache {
            scanned_at: Some(iso_from_ms(now)),
            ..StorageCache::default()
        };
        assert!(
            !service
                .snapshot(&lay, &settings(0, Enforce::Warn), now + 5_000, &disks)
                .stale
        );
        assert!(
            service
                .snapshot(&lay, &settings(0, Enforce::Warn), now + 5_400_001, &disks)
                .stale
        );
    }

    #[test]
    fn used_ratio_is_null_without_a_quota() {
        let tmp = tempfile::tempdir().unwrap();
        let service = StorageService::new(tmp.path());
        let disks = FakeDisks(Vec::new());
        let lay = layout(tmp.path());
        *service.lock() = StorageCache {
            totals: Totals {
                bytes: 500,
                files: 1,
            },
            ..StorageCache::default()
        };
        let none = service.snapshot(&lay, &settings(0, Enforce::Warn), ms_now(), &disks);
        assert_eq!(none.used_ratio, None);
        let half = service.snapshot(&lay, &settings(1000, Enforce::Warn), ms_now(), &disks);
        assert_eq!(half.used_ratio, Some(0.5));
    }

    #[test]
    fn volumes_list_each_drive_once_and_skip_unready_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let drive = drive_of(tmp.path());
        let disks = FakeDisks(vec![(
            drive.clone(),
            Space {
                free_bytes: 42,
                total_bytes: 100,
            },
        )]);
        let lay = StorageLayout {
            data_dir: tmp.path().join("data"),
            servers_root: Some(tmp.path().join("servers")),
            servers: Vec::new(),
        };
        let found = volumes(&lay, &disks);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].free_bytes, 42);
        assert_eq!(found[0].total_bytes, 100);
        assert!(volumes(&lay, &FakeDisks(Vec::new())).is_empty());
    }

    #[test]
    fn headroom_checks_free_space_always_and_quota_only_in_block_mode() {
        let fresh = fresh_view(Enforce::Block, 1000, 900);
        let err = assert_storage_headroom(&fresh, 200, Some(1_000_000)).unwrap_err();
        assert_eq!(err.code, "storage_quota_exceeded");
        let warn = fresh_view(Enforce::Warn, 1000, 900);
        assert!(
            assert_storage_headroom(&warn, 200, None).is_ok(),
            "warn mode never blocks on quota"
        );
        let off = fresh_view(Enforce::Off, 1000, 900);
        assert!(assert_storage_headroom(&off, 200, None).is_ok());

        let disk = fresh_view(Enforce::Warn, 0, 0);
        let full = assert_storage_headroom(&disk, 1000, Some(1199)).unwrap_err();
        assert_eq!(full.code, "disk_full");
        assert!(
            assert_storage_headroom(&disk, 1000, Some(1200)).is_ok(),
            "1.2 times is enough"
        );
    }

    #[test]
    fn quota_is_not_enforced_on_stale_or_partial_data() {
        let mut stale = fresh_view(Enforce::Block, 1000, 900);
        stale.stale = true;
        assert!(assert_storage_headroom(&stale, 500, None).is_ok());
        let mut partial = fresh_view(Enforce::Block, 1000, 900);
        partial.roots = vec![RootUsage {
            path: "x".into(),
            bytes: 0,
            files: 0,
            partial: true,
            duration_ms: 0,
            scanned_at: iso_now(),
            error: None,
        }];
        assert!(assert_storage_headroom(&partial, 500, None).is_ok());
    }

    #[test]
    fn format_bytes_matches_node() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(1024 * 1024 * 1024), "1.0 GB");
        assert_eq!(format_bytes(5 * 1024 * 1024 * 1024 * 1024), "5.0 TB");
    }

    #[test]
    fn cache_keeps_nodes_key_order() {
        let text = serde_json::to_string(&StorageCache::default()).unwrap();
        let order = [
            "schemaVersion",
            "totals",
            "roots",
            "folders",
            "volumes",
            "scannedAt",
            "status",
            "error",
        ];
        let mut at = 0;
        for key in order {
            let found = text[at..].find(&format!("\"{key}\"")).map(|i| i + at);
            assert!(found.is_some(), "{key} missing or out of order in {text}");
            at = found.unwrap_or(0);
        }
    }

    #[test]
    fn a_bad_cache_file_reads_as_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let service = StorageService::new(tmp.path());
        fs::create_dir_all(tmp.path().join("cache")).unwrap();
        fs::write(
            tmp.path().join("cache").join("storage-usage.json"),
            b"{not json",
        )
        .unwrap();
        service.load();
        assert_eq!(*service.lock(), StorageCache::default());
    }

    #[tokio::test]
    async fn rescan_writes_the_cache_and_a_new_service_reads_it_back() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        fs::create_dir_all(data.join("sub")).unwrap();
        fs::write(data.join("a.bin"), vec![0u8; 300]).unwrap();
        fs::write(data.join("sub").join("b.bin"), vec![0u8; 700]).unwrap();
        let lay = layout(&data);
        let service = StorageService::new(tmp.path());
        service.rescan(&lay, &settings(0, Enforce::Warn)).await;
        let disks = FakeDisks(Vec::new());
        let view = service.snapshot(&lay, &settings(0, Enforce::Warn), ms_now(), &disks);
        assert_eq!(
            view.totals,
            Totals {
                bytes: 1000,
                files: 2
            }
        );
        assert_eq!(view.status, "idle");
        assert!(!view.stale);
        let reloaded = StorageService::new(tmp.path());
        reloaded.load();
        assert_eq!(
            reloaded.lock().totals,
            Totals {
                bytes: 1000,
                files: 2
            }
        );
    }
}
