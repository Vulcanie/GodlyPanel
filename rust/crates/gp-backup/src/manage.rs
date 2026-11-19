//! Deleting, recompressing, trimming and sweeping backups: ports of `deleteBackup`, `recompressBackup`, `applyRetention`
//! and `sweepPartialBackups`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};

pub use crate::listing::list_backups;

use crate::archive::{recompress, verify};
use crate::layout::{archive_path, format_for_file, split_archive_name};
use crate::listing::Backup;
use crate::manifest::{parse_record, write_record, Record};
use crate::ports::{Disk, EventSink};
use crate::retention::{plan_retention, Item, LocalRules};
use crate::settings::PanelBackupConfig;
use crate::types::{BackupError, Format, Level};

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

fn io_error(err: io::Error) -> BackupError {
    BackupError::new("io_error", 500, err.to_string())
}

/// Removes files, ignoring ones that are already gone.
fn remove_if_present(path: &Path) -> Result<(), BackupError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_error(err)),
    }
}

/// Removes archives (by file name) and their records (`<id>.json`). Failures are ignored, as in the retention rules.
pub fn remove_files(dir: &Path, names: &[String]) {
    for name in names {
        let _ = fs::remove_file(dir.join(name));
        if let Some((stem, _)) = split_archive_name(name) {
            let _ = fs::remove_file(dir.join(format!("{stem}.json")));
        }
    }
}

fn item_of(backup: &Backup) -> Item {
    Item {
        name: format!("{}{}", backup.id, backup.format.extension()),
        id: backup.id.clone(),
        kind: backup.kind,
        when: backup.created_at.clone(),
        size_bytes: backup.size_bytes,
    }
}

/// Applies the keep rules to a server's backups and removes what they doom. Returns the removed ids.
pub fn apply_retention(dir: &Path, rules: &LocalRules, now: DateTime<Utc>) -> Vec<String> {
    let items: Vec<Item> = list_backups(dir).iter().map(item_of).collect();
    // The plan names ids (a local folder deletes by id); the files are removed by their archive names.
    let doomed = plan_retention(&items, rules, now);
    let names: Vec<String> = items
        .iter()
        .filter(|item| doomed.contains(&item.id))
        .map(|item| item.name.clone())
        .collect();
    remove_files(dir, &names);
    doomed
}

/// Removes one backup's archive and record. The id is checked first; an unknown one is `not_found`.
pub fn delete_backup(
    events: &dyn EventSink,
    server: &str,
    dir: &Path,
    id: &str,
) -> Result<(), BackupError> {
    let file = archive_path(dir, id)?
        .ok_or_else(|| BackupError::new("not_found", 404, "That backup doesn't exist."))?;
    remove_if_present(&file)?;
    remove_if_present(&dir.join(format!("{id}.json")))?;
    events.event(
        "backup.deleted",
        "info",
        server,
        &format!("Deleted backup {id}."),
        None,
    );
    Ok(())
}

/// The result of [`recompress_backup`]: sizes of the archive files, and whether nothing was done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recompressed {
    pub id: String,
    pub before: u64,
    pub after: u64,
    pub skipped: bool,
}

/// `formatBytes` from the storage service: `0 B`, then the largest unit up to TB, with one decimal above bytes.
pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".into();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let exponent = ((bytes as f64).ln() / 1024f64.ln()).floor().min(4.0) as usize;
    let scaled = bytes as f64 / 1024f64.powi(exponent as i32);
    if exponent == 0 {
        format!("{scaled:.0} {}", UNITS[exponent])
    } else {
        format!("{scaled:.1} {}", UNITS[exponent])
    }
}

/// Rewrites one backup in another format or level. The new archive replaces the old one only once it reads back; a
/// failure at any step keeps the old backup. Refusals (format, level, id, missing backup, room) come before any work.
#[allow(clippy::too_many_arguments)]
pub async fn recompress_backup(
    events: &dyn EventSink,
    disk: &dyn Disk,
    panel: &PanelBackupConfig,
    server: &str,
    dir: &Path,
    id: &str,
    format: &str,
    level: &str,
) -> Result<Recompressed, BackupError> {
    let format = Format::parse(format).ok_or_else(|| {
        BackupError::bad("bad_format", "format must be \"zip\", \"zstd\" or \"xz\".")
    })?;
    let level = Level::parse(level).ok_or_else(|| {
        BackupError::bad(
            "bad_level",
            "level must be \"fast\", \"balanced\" or \"max\".",
        )
    })?;
    let old = archive_path(dir, id)?
        .ok_or_else(|| BackupError::new("not_found", 404, "That backup doesn't exist."))?;
    let record_file = dir.join(format!("{id}.json"));
    let record: Option<Record> = fs::read_to_string(&record_file)
        .ok()
        .and_then(|text| parse_record(&text).ok());
    let before = fs::metadata(&old).map_err(io_error)?.len();
    let same_level = record
        .as_ref()
        .is_some_and(|r| r.manifest.archive_level == level.as_str());
    if format_for_file(&old.to_string_lossy()) == Some(format) && same_level {
        return Ok(Recompressed {
            id: id.to_string(),
            before,
            after: before,
            skipped: true,
        });
    }

    // Room for the unpacked files and the new archive, plus the minimum free space. Without a record, three times the
    // archive is a generous stand-in for the unpacked size.
    let min_free = panel.min_free_gb * GIB;
    let needed = 1.1
        * record
            .as_ref()
            .map_or(before as f64 * 3.0, |r| r.bytes_before as f64);
    let free = disk
        .free_bytes(dir)
        .map_err(|err| BackupError::new("io_error", 500, err))? as f64;
    if free < needed + min_free {
        return Err(BackupError::new(
            "no_room",
            507,
            format!(
                "Not enough room to recompress {id}: about {:.1} GB is needed, and {} GB must stay free.",
                needed / GIB,
                panel.min_free_gb
            ),
        ));
    }

    // Written and read back in `<id>.verify` under the real name, then renamed over the old one: the old backup is only
    // replaced once the new one reads back.
    let new_file: PathBuf = dir.join(format!("{id}{}", format.extension()));
    let scratch = dir.join(format!("{id}.verify"));
    let staged = scratch.join(format!("{id}{}", format.extension()));
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch).map_err(io_error)?;

    let (src, dst, target_format, target_level) = (old.clone(), staged.clone(), format, level);
    let written =
        tokio::task::spawn_blocking(move || recompress(&src, &dst, target_format, target_level))
            .await
            .map_err(|err| BackupError::new("io_error", 500, err.to_string()))?;
    if let Err(err) = written {
        let _ = fs::remove_dir_all(&scratch);
        return Err(err);
    }
    let check = staged.clone();
    let readable = tokio::task::spawn_blocking(move || verify(&check))
        .await
        .map_err(|err| BackupError::new("io_error", 500, err.to_string()))?;
    if readable.is_err() {
        let _ = fs::remove_dir_all(&scratch);
        return Err(BackupError::new(
            "verify_failed",
            500,
            "The recompressed backup couldn't be read back, so the old one was kept.",
        ));
    }
    fs::rename(&staged, &new_file).map_err(io_error)?;
    let _ = fs::remove_dir_all(&scratch);
    let after = fs::metadata(&new_file).map_err(io_error)?.len();

    // The record follows the new archive. If its write fails, the new archive goes and the old one stays.
    if let Some(mut record) = record {
        record.manifest.archive_format = format.as_str().to_string();
        record.manifest.archive_level = level.as_str().to_string();
        record.size_bytes = after;
        record.bytes_after = after;
        if let Err(err) = write_record(&record_file, &record) {
            if new_file != old {
                let _ = fs::remove_file(&new_file);
            }
            return Err(io_error(err));
        }
    }
    // Only now, with the new archive in place and recorded, does the old one go.
    if new_file != old {
        remove_if_present(&old)?;
    }
    events.event(
        "backup.recompressed",
        "info",
        server,
        &format!(
            "Recompressed backup {id}: {} -> {}.",
            format_bytes(before),
            format_bytes(after)
        ),
        None,
    );
    Ok(Recompressed {
        id: id.to_string(),
        before,
        after,
        skipped: false,
    })
}

/// Removes leftovers of a backup that stopped part way: `*.partial` files and `<id>.verify` folders, older than an hour,
/// in each server's folder under `root`. Returns the removed paths. A folder that can't be read is skipped.
pub fn sweep_partial_backups(root: &Path, now: SystemTime) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let Ok(servers) = fs::read_dir(root) else {
        return removed;
    };
    for server in servers.flatten() {
        let dir = server.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(files) = fs::read_dir(&dir) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            let name = path.to_string_lossy();
            let is_partial = !path.is_dir() && name.ends_with(".partial");
            let is_scratch = path.is_dir() && name.ends_with(".verify");
            if !is_partial && !is_scratch {
                continue;
            }
            let old_enough = fs::metadata(&path)
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > Duration::from_secs(3600));
            if !old_enough {
                continue;
            }
            let gone = if is_scratch {
                fs::remove_dir_all(&path).is_ok()
            } else {
                fs::remove_file(&path).is_ok()
            };
            if gone {
                removed.push(path);
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn format_bytes_matches_the_node_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024 * 1024), "3.0 TB");
    }

    #[test]
    fn remove_files_takes_the_record_with_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a_1_manual.zip"), b"x").unwrap();
        fs::write(dir.path().join("a_1_manual.json"), b"{}").unwrap();
        remove_files(dir.path(), &["a_1_manual.zip".to_string()]);
        assert!(!dir.path().join("a_1_manual.zip").exists());
        assert!(!dir.path().join("a_1_manual.json").exists());
    }

    #[test]
    fn delete_unknown_id_is_not_found_and_bad_id_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let events = crate::ports::fakes::FakeEvents::default();
        let missing = delete_backup(&events, "S", dir.path(), "a_1_manual").unwrap_err();
        assert_eq!((missing.code, missing.status), ("not_found", 404));
        let bad = delete_backup(&events, "S", dir.path(), "..%2Fx").unwrap_err();
        assert_eq!(bad.code, "bad_id");
        assert!(events.kinds().is_empty());
    }

    #[test]
    fn delete_removes_archive_and_record_and_logs() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("S_1_manual.tar.zst"), b"x").unwrap();
        fs::write(dir.path().join("S_1_manual.json"), b"{}").unwrap();
        let events = crate::ports::fakes::FakeEvents::default();
        delete_backup(&events, "S", dir.path(), "S_1_manual").unwrap();
        assert!(!dir.path().join("S_1_manual.tar.zst").exists());
        assert!(!dir.path().join("S_1_manual.json").exists());
        assert_eq!(
            events.messages("backup.deleted"),
            vec!["Deleted backup S_1_manual.".to_string()]
        );
    }

    #[test]
    fn sweep_takes_only_old_partials_in_server_folders() {
        let root = tempfile::tempdir().unwrap();
        let server = root.path().join("srv-123456");
        fs::create_dir_all(&server).unwrap();
        fs::write(server.join("a.zip.partial"), b"x").unwrap();
        fs::write(server.join("b.zip"), b"x").unwrap();
        let later = SystemTime::now() + Duration::from_secs(2 * 3600);
        let removed = sweep_partial_backups(root.path(), later);
        assert_eq!(removed.len(), 1);
        assert!(server.join("b.zip").exists());
        assert!(sweep_partial_backups(root.path(), SystemTime::now()).is_empty());
    }
}

#[cfg(test)]
mod recompress_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::create::{create_backup, CreateRequest, Created, Deps};
    use crate::ports::fakes::{FakeConfig, FakeDisk, FakeEvents, FakeGate, FakeRcon, FakeSettle};
    use crate::ports::ServerView;
    use crate::settings::PanelBackupConfig;
    use crate::specs::Env;
    use crate::types::Kind;

    /// A zip backup of a small Conan-like world, made by the service, in its server folder.
    async fn zip_backup(root: &Path, name: &str) -> (PathBuf, String) {
        let install = root.join("install");
        let saved = install.join("ConanSandbox").join("Saved");
        fs::create_dir_all(&saved).unwrap();
        fs::write(saved.join("world.sav"), vec![7u8; 4096]).unwrap();
        let server = ServerView {
            name: name.into(),
            install_dir: Some(install.clone()),
            working_dir: Some(install),
            template_type: Some("conan".into()),
            ..ServerView::default()
        };
        let config = FakeConfig {
            panel: PanelBackupConfig {
                root: root.join("backups"),
                min_free_gb: 0.0,
                ..PanelBackupConfig::default()
            },
            ..FakeConfig::default()
        };
        let (gate, rcon, events, disk, settle, env) = (
            FakeGate::new(false),
            FakeRcon::default(),
            FakeEvents::default(),
            FakeDisk(1 << 40),
            FakeSettle::default(),
            Env::default(),
        );
        let deps = Deps {
            gate: &gate,
            rcon: &rcon,
            events: &events,
            disk: &disk,
            settle: &settle,
            config: &config,
            env: &env,
        };
        let made = match create_backup(
            &deps,
            &server,
            CreateRequest::new(Kind::Manual),
            chrono::Utc::now(),
        )
        .await
        .unwrap()
        {
            Created::Made(made) => *made,
            Created::Skipped { .. } => panic!("skipped"),
        };
        let dir = root
            .join("backups")
            .join(crate::layout::server_dir_name(name));
        (dir, made.id)
    }

    fn panel_config(root: &Path) -> PanelBackupConfig {
        PanelBackupConfig {
            root: root.join("backups"),
            min_free_gb: 0.0,
            ..PanelBackupConfig::default()
        }
    }

    #[tokio::test]
    async fn zip_becomes_zstd_and_the_record_follows() {
        let root = tempfile::tempdir().unwrap();
        let (dir, id) = zip_backup(root.path(), "Recomp").await;
        let events = FakeEvents::default();
        let disk = FakeDisk(1 << 40);
        let panel = panel_config(root.path());
        let before_record =
            parse_record(&fs::read_to_string(dir.join(format!("{id}.json"))).unwrap()).unwrap();

        let out = recompress_backup(&events, &disk, &panel, "Recomp", &dir, &id, "zstd", "fast")
            .await
            .unwrap();
        assert!(!out.skipped);
        assert!(
            !dir.join(format!("{id}.zip")).exists(),
            "the old zip is removed"
        );
        assert!(dir.join(format!("{id}.tar.zst")).exists());
        assert!(
            !dir.join(format!("{id}.verify")).exists(),
            "the scratch folder is cleared"
        );
        let after_record =
            parse_record(&fs::read_to_string(dir.join(format!("{id}.json"))).unwrap()).unwrap();
        assert_eq!(after_record.manifest.archive_format, "zstd");
        assert_eq!(after_record.manifest.archive_level, "fast");
        assert_eq!(after_record.bytes_after, out.after);
        assert_eq!(after_record.size_bytes, out.after);
        assert_eq!(
            after_record.bytes_before, before_record.bytes_before,
            "the source size is kept"
        );
        assert_eq!(
            after_record.manifest.fingerprint,
            before_record.manifest.fingerprint
        );
        assert_eq!(events.messages("backup.recompressed").len(), 1);

        let again = recompress_backup(&events, &disk, &panel, "Recomp", &dir, &id, "zstd", "fast")
            .await
            .unwrap();
        assert!(again.skipped, "the same format and level is left alone");
    }

    #[tokio::test]
    async fn refusals_come_before_any_work() {
        let root = tempfile::tempdir().unwrap();
        let (dir, id) = zip_backup(root.path(), "Refuse").await;
        let events = FakeEvents::default();
        let disk = FakeDisk(1 << 40);
        let panel = panel_config(root.path());
        let bad_format =
            recompress_backup(&events, &disk, &panel, "Refuse", &dir, &id, "rar", "fast").await;
        assert_eq!(bad_format.unwrap_err().code, "bad_format");
        let bad_level =
            recompress_backup(&events, &disk, &panel, "Refuse", &dir, &id, "zstd", "ultra").await;
        assert_eq!(bad_level.unwrap_err().code, "bad_level");
        let bad_id = recompress_backup(
            &events, &disk, &panel, "Refuse", &dir, "../x", "zstd", "fast",
        )
        .await;
        assert_eq!(bad_id.unwrap_err().code, "bad_id");
        let missing = recompress_backup(
            &events,
            &disk,
            &panel,
            "Refuse",
            &dir,
            "Refuse_none_manual",
            "zstd",
            "fast",
        )
        .await;
        assert_eq!(missing.unwrap_err().code, "not_found");
        assert!(
            dir.join(format!("{id}.zip")).exists(),
            "nothing was touched"
        );
    }

    #[tokio::test]
    async fn a_corrupt_archive_keeps_the_old_one_and_leaves_no_scratch() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("backups").join("garbage");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("G_1_manual.zip"), b"not a zip at all").unwrap();
        let events = FakeEvents::default();
        let disk = FakeDisk(1 << 40);
        let panel = panel_config(root.path());
        let result = recompress_backup(
            &events,
            &disk,
            &panel,
            "G",
            &dir,
            "G_1_manual",
            "zstd",
            "fast",
        )
        .await;
        assert!(result.is_err());
        assert!(dir.join("G_1_manual.zip").exists(), "the old file stays");
        assert!(!dir.join("G_1_manual.verify").exists());
        assert!(!dir.join("G_1_manual.tar.zst").exists());
        assert!(events.messages("backup.recompressed").is_empty());
    }
}
