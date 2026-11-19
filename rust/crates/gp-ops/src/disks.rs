//! Free space per drive, and the low-disk check (Node's `checkDisks` in notifier.js).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

pub const GIB: f64 = 1_073_741_824.0;
/// A drive that stays low is reported again after this long (Node's REWARN_MS).
pub const REWARN_MS: i64 = 6 * 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    pub free_bytes: u64,
    pub total_bytes: u64,
}

/// Free space of the drive a path sits on. `None` when the drive is not ready.
pub trait DiskSpace: Send + Sync {
    fn space_for(&self, root: &Path) -> Option<Space>;
}

/// The machine's real drives, through `sysinfo`.
pub struct SystemDisks;

impl DiskSpace for SystemDisks {
    fn space_for(&self, root: &Path) -> Option<Space> {
        let disks = sysinfo::Disks::new_with_refreshed_list().ok()?;
        let wanted = mount_key(root);
        disks
            .iter()
            .find(|d| mount_key(d.mount_point()) == wanted)
            .map(|d| Space {
                free_bytes: d.available_space(),
                total_bytes: d.total_space(),
            })
    }
}

/// The drive part of a path: `C:\` for `C:\games\x`, `/` on Unix. Empty for a relative path.
pub fn drive_of(path: &Path) -> PathBuf {
    path.ancestors()
        .last()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

fn mount_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    let trimmed = text.trim_end_matches(['\\', '/']);
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LowDisk {
    pub drive: String,
    pub free_bytes: u64,
}

/// An activity entry for the feed (`disk.low`). Delivery is the caller's job.
#[derive(Debug, Clone, PartialEq)]
pub struct DiskEvent {
    pub kind: &'static str,
    pub level: &'static str,
    pub message: String,
    pub drive: String,
    pub free_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiskCheck {
    pub low: Vec<LowDisk>,
    pub events: Vec<DiskEvent>,
}

/// Remembers when each low drive was last reported, so the warning repeats at most every six hours.
#[derive(Debug, Default)]
pub struct DiskWatch {
    warned_at: HashMap<String, i64>,
}

impl DiskWatch {
    /// `folders` are the paths whose drives are checked (servers root, backups folder, data folder).
    /// `limit_gb` of 0 or less turns the check off. Drive names are upper case, as in Node.
    pub fn check(
        &mut self,
        folders: &[PathBuf],
        limit_gb: f64,
        disks: &dyn DiskSpace,
        now: i64,
    ) -> DiskCheck {
        let mut result = DiskCheck::default();
        let limit = limit_gb * GIB;
        if limit <= 0.0 {
            return result;
        }
        let mut seen: Vec<String> = Vec::new();
        for folder in folders {
            let root = drive_of(folder);
            let drive = root.to_string_lossy().to_uppercase();
            if seen.contains(&drive) {
                continue;
            }
            seen.push(drive.clone());
            let Some(space) = disks.space_for(&root) else {
                continue;
            };
            let free = space.free_bytes;
            if free as f64 >= limit {
                self.warned_at.remove(&drive);
                continue;
            }
            result.low.push(LowDisk {
                drive: drive.clone(),
                free_bytes: free,
            });
            let last = self.warned_at.get(&drive).copied().unwrap_or(0);
            if now - last < REWARN_MS {
                continue;
            }
            self.warned_at.insert(drive.clone(), now);
            let shown = drive.trim_end_matches('\\');
            result.events.push(DiskEvent {
                kind: "disk.low",
                level: "warn",
                message: format!(
                    "Drive {shown} has only {:.1} GB free. Servers and backups on it may stop working.",
                    free as f64 / GIB
                ),
                drive,
                free_bytes: free,
            });
        }
        result
    }
}

/// A fixed table of drives for tests.
#[cfg(test)]
pub(crate) struct FakeDisks(pub Vec<(PathBuf, Space)>);

#[cfg(test)]
impl DiskSpace for FakeDisks {
    fn space_for(&self, root: &Path) -> Option<Space> {
        let key = mount_key(root);
        self.0
            .iter()
            .find(|(m, _)| mount_key(m) == key)
            .map(|(_, s)| *s)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    const GB: u64 = 1_073_741_824;
    /// A realistic time: the warning memory starts empty, so small values would look "recently warned".
    const NOW: i64 = 1_700_000_000_000;

    fn disks(free: u64, root: &Path) -> FakeDisks {
        FakeDisks(vec![(
            root.to_path_buf(),
            Space {
                free_bytes: free,
                total_bytes: 500 * GB,
            },
        )])
    }

    #[test]
    fn low_drive_is_reported_once_then_every_six_hours() {
        let tmp = tempfile::tempdir().unwrap();
        let root = drive_of(tmp.path());
        let folders = vec![root.join("servers"), root.join("backups")];
        let fake = disks(5 * GB, &root);
        let mut watch = DiskWatch::default();
        let first = watch.check(&folders, 10.0, &fake, NOW);
        assert_eq!(
            first.low.len(),
            1,
            "two folders on one drive give one entry"
        );
        assert_eq!(first.events.len(), 1);
        assert_eq!(first.events[0].kind, "disk.low");
        assert!(first.events[0].message.contains("has only 5.0 GB free"));
        let soon = watch.check(&folders, 10.0, &fake, NOW + REWARN_MS - 1);
        assert_eq!(soon.low.len(), 1, "still low, still listed");
        assert!(soon.events.is_empty(), "not re-warned inside six hours");
        let later = watch.check(&folders, 10.0, &fake, NOW + REWARN_MS);
        assert_eq!(later.events.len(), 1, "re-warned after six hours");
    }

    #[test]
    fn recovery_rearms_the_warning() {
        let tmp = tempfile::tempdir().unwrap();
        let root = drive_of(tmp.path());
        let folders = vec![root.join("servers")];
        let mut watch = DiskWatch::default();
        assert_eq!(
            watch
                .check(&folders, 10.0, &disks(GB, &root), NOW)
                .events
                .len(),
            1
        );
        let ok = watch.check(&folders, 10.0, &disks(20 * GB, &root), NOW + 1);
        assert!(ok.low.is_empty());
        assert_eq!(
            watch
                .check(&folders, 10.0, &disks(GB, &root), NOW + 2)
                .events
                .len(),
            1,
            "back above the limit, so the next low reading warns at once"
        );
    }

    #[test]
    fn zero_limit_turns_the_check_off_and_missing_drive_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = drive_of(tmp.path());
        let folders = vec![root.join("servers")];
        let mut watch = DiskWatch::default();
        assert!(watch
            .check(&folders, 0.0, &disks(0, &root), 0)
            .low
            .is_empty());
        let empty = FakeDisks(Vec::new());
        assert!(watch.check(&folders, 10.0, &empty, 0).low.is_empty());
    }

    #[test]
    fn drive_of_takes_the_root_part() {
        let tmp = tempfile::tempdir().unwrap();
        let root = drive_of(tmp.path());
        assert_eq!(drive_of(&root.join("a").join("b")), root);
        assert_eq!(drive_of(Path::new("relative/dir")), PathBuf::new());
    }
}
