#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Records and folders written by the real Node app (fixtures made by `createBackup` in backupService.js on Windows,
//! with zip, zstd and xz archives), and the fingerprint digest Node computes for the same scan numbers.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use gp_backup::fingerprint::{fingerprint_of, scan_spec, SpecScan};
use gp_backup::layout::server_dir_name;
use gp_backup::listing::list_backups;
use gp_backup::manifest::{parse_record, to_node_json};
use gp_backup::types::{Format, Kind};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("node-backup")
}

fn set_mtime(path: &Path, micros: u64) {
    let file = OpenOptions::new().write(true).open(path).expect("open");
    file.set_modified(UNIX_EPOCH + Duration::from_micros(micros))
        .expect("set mtime");
}

#[test]
fn server_folder_name_is_the_one_node_made() {
    assert_eq!(server_dir_name("Fixture Backup"), "Fixture-Backup-9f961b");
    let on_disk = fixture_dir()
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    assert_eq!(on_disk.as_deref(), Some("node-backup"));
}

#[test]
fn node_records_parse_and_write_back_byte_for_byte() {
    let mut count = 0;
    for entry in fs::read_dir(fixture_dir()).expect("fixture") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let text = fs::read_to_string(&path).expect("read");
        let record = parse_record(&text).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        assert_eq!(
            to_node_json(&record).expect("write"),
            text,
            "{} changes when written back",
            path.display()
        );
        assert_eq!(record.manifest.format, 1);
        assert_eq!(record.manifest.entries.len(), 1);
        assert_eq!(record.manifest.entries[0].kind, "dir");
        assert_eq!(record.manifest.entries[0].exclude, vec!["Logs".to_string()]);
        count += 1;
    }
    assert_eq!(count, 3);
}

#[test]
fn node_folder_lists_with_formats_kinds_and_records() {
    let list = list_backups(&fixture_dir());
    assert_eq!(list.len(), 3);
    assert!(
        list[0].id.ends_with("_pre-update"),
        "newest first: {}",
        list[0].id
    );

    let by_suffix = |suffix: &str| {
        list.iter()
            .find(|b| b.id.ends_with(suffix))
            .expect("present")
    };
    let manual = by_suffix("_manual");
    assert_eq!(
        (manual.format, manual.kind, manual.level.as_deref()),
        (Format::Zip, Kind::Manual, Some("balanced"))
    );
    let scheduled = by_suffix("_scheduled");
    assert_eq!(
        (scheduled.format, scheduled.kind, scheduled.level.as_deref()),
        (Format::Zstd, Kind::Scheduled, Some("fast"))
    );
    let pre = by_suffix("_pre-update");
    assert_eq!(
        (pre.format, pre.kind, pre.level.as_deref()),
        (Format::Xz, Kind::PreUpdate, Some("max"))
    );

    for backup in &list {
        assert!(backup.has_record);
        assert_eq!(backup.mode.as_deref(), Some("offline"));
        assert_eq!(backup.consistent, Some(true));
        // level.dat (8 bytes) plus settings.ini (20 bytes), or 24 bytes after the third backup changed the settings.
        let source = if backup.kind == Kind::PreUpdate {
            32
        } else {
            28
        };
        assert_eq!(backup.source_bytes, Some(source));
        assert_eq!(backup.bytes_before, Some(source));
        assert_eq!(backup.entries.len(), 1);
        assert_eq!(backup.entries[0].label.as_deref(), Some("World"));
        assert_eq!(backup.fingerprint.as_deref().map(str::len), Some(40));
        let archive = fixture_dir().join(format!("{}{}", backup.id, backup.format.extension()));
        assert_eq!(
            backup.size_bytes,
            fs::metadata(archive).expect("archive").len()
        );
    }
}

#[test]
fn fingerprint_matches_node_for_the_same_scan() {
    // The same files, sizes and times as the Node check (fingerprint_golden.mjs): 10, 5 and 3 bytes counted, Logs
    // left out, newest file at 1700000000456.5 ms.
    let dir = tempfile::tempdir().expect("tempdir");
    let world = dir.path().join("World");
    fs::create_dir_all(world.join("Config")).expect("mkdir");
    fs::create_dir_all(world.join("Logs")).expect("mkdir");
    fs::write(world.join("world.sav"), vec![0u8; 10]).expect("write");
    fs::write(world.join("Config").join("settings.ini"), vec![0u8; 5]).expect("write");
    fs::write(world.join("Logs").join("game.log"), vec![0u8; 999]).expect("write");
    fs::write(world.join("Logs.txt"), vec![0u8; 3]).expect("write");
    // Microseconds since 1970, so 456.5 ms is exact.
    set_mtime(&world.join("world.sav"), 1_700_000_000_123_000);
    set_mtime(
        &world.join("Config").join("settings.ini"),
        1_700_000_000_456_500,
    );
    set_mtime(&world.join("Logs").join("game.log"), 1_700_000_000_999_000);
    set_mtime(&world.join("Logs.txt"), 1_700_000_000_100_000);

    let mut scan = scan_spec(&world, &["Logs".to_string()]);
    assert_eq!((scan.bytes, scan.file_count), (18, 3));
    assert_eq!(scan.newest_mtime_ms, 1_700_000_000_456.5);
    scan.path = "C:\\Golden\\World".to_string();
    let other = SpecScan {
        path: "C:\\Golden\\Other".to_string(),
        bytes: 0,
        newest_mtime_ms: 0.0,
        file_count: 0,
        exclude: vec!["B".to_string(), "a".to_string()],
    };
    assert_eq!(
        fingerprint_of(&[scan, other]),
        "584fb65ed22df79570783f565e20ecc6ef661479"
    );
}
