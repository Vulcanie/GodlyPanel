//! Finding a server's backups by file name, as `listBackups` does. The record beside an archive is optional: without
//! one the backup is listed with kind `Unknown`. A `.partial` is never listed. Reading is tolerant (any missing key is
//! `None`), so a record Node or a hand edit left short still lists.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value};

use crate::layout::split_archive_name;
use crate::types::{Format, Kind};

/// One entry of a backup's `entries`, as the listing shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedEntry {
    pub label: Option<String>,
    pub path: Option<String>,
}

/// One backup in a server's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    pub id: String,
    /// From the archive's file name.
    pub format: Format,
    /// From the record: `fast`, `balanced` or `max`.
    pub level: Option<String>,
    /// From the record. `Unknown` when there is no record, or when its kind is not one this code knows.
    pub kind: Kind,
    pub reason: Option<String>,
    /// From the record, else the archive's modified time (ISO, UTC, milliseconds).
    pub created_at: String,
    /// The archive's size on disk.
    pub size_bytes: u64,
    pub source_bytes: Option<u64>,
    pub mode: Option<String>,
    pub consistent: Option<bool>,
    pub server_was_running: Option<bool>,
    pub entries: Vec<ListedEntry>,
    pub has_record: bool,
    pub fingerprint: Option<String>,
    pub bytes_before: Option<u64>,
    pub bytes_after: Option<u64>,
}

/// Reads `<id>.json` as an object. Anything else (missing, unreadable, not an object) is no record.
fn read_record(dir: &Path, id: &str) -> Option<Map<String, Value>> {
    let text = fs::read_to_string(dir.join(format!("{id}.json"))).ok()?;
    match serde_json::from_str::<Value>(&text).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn text(map: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    map?.get(key)?.as_str().map(str::to_string)
}

fn number(map: Option<&Map<String, Value>>, key: &str) -> Option<u64> {
    map?.get(key)?.as_u64()
}

fn flag(map: Option<&Map<String, Value>>, key: &str) -> Option<bool> {
    map?.get(key)?.as_bool()
}

fn entries_of(map: Option<&Map<String, Value>>) -> Vec<ListedEntry> {
    let Some(items) = map.and_then(|m| m.get("entries")).and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .map(|item| {
            let object = item.as_object();
            ListedEntry {
                label: text(object, "label"),
                path: text(object, "path"),
            }
        })
        .collect()
}

/// ISO time in UTC with milliseconds, as JavaScript's `toISOString` writes it.
fn iso_millis(time: std::time::SystemTime) -> String {
    DateTime::<Utc>::from(time).to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Lists the backups in a server's folder, newest first. A folder that cannot be read lists as empty. Each id appears
/// once: when a `.zip` and a `.tar.zst` share a stem, the one whose name sorts first is the backup and the other is
/// ignored. (Node takes whichever the folder listing gives first; sorting makes that deterministic.)
pub fn list_backups(server_dir: &Path) -> Vec<Backup> {
    let Ok(read) = fs::read_dir(server_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();

    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for name in names {
        let Some((stem, format)) = split_archive_name(&name) else {
            continue;
        };
        if stem.is_empty() || seen.contains(stem) {
            continue;
        }
        let Ok(meta) = fs::metadata(server_dir.join(&name)) else {
            continue;
        };
        seen.insert(stem.to_string());

        let record = read_record(server_dir, stem);
        let map = record.as_ref();
        let created_at = text(map, "createdAt")
            .unwrap_or_else(|| meta.modified().map(iso_millis).unwrap_or_default());
        out.push(Backup {
            id: stem.to_string(),
            format,
            level: text(map, "archiveLevel"),
            kind: text(map, "kind").map_or(Kind::Unknown, |kind| Kind::parse(&kind)),
            reason: text(map, "reason"),
            created_at,
            size_bytes: meta.len(),
            source_bytes: number(map, "sourceBytes"),
            mode: text(map, "mode"),
            consistent: flag(map, "consistent"),
            server_was_running: flag(map, "serverWasRunning"),
            entries: entries_of(map),
            has_record: record.is_some(),
            fingerprint: text(map, "fingerprint"),
            bytes_before: number(map, "bytesBefore"),
            bytes_after: number(map, "bytesAfter"),
        });
    }
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, body: &[u8]) {
        fs::write(dir.join(name), body).expect("write");
    }

    #[test]
    fn lists_by_file_name_newest_first_and_skips_partials() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        write(root, "Fake_20260101-000000_manual.zip", b"aaaa");
        write(root, "Fake_20260102-000000_scheduled.tar.zst", b"bb");
        write(root, "Fake_20260103-000000_manual.zip.partial", b"half");
        write(root, "Fake_20260104-000000_manual.zip.recompress", b"x");
        write(root, "notes.txt", b"x");

        let list = list_backups(root);
        let ids: Vec<&str> = list.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "Fake_20260102-000000_scheduled",
                "Fake_20260101-000000_manual"
            ]
        );
        assert_eq!(list[0].format, Format::Zstd);
        assert_eq!(list[1].format, Format::Zip);
        assert_eq!(list[1].size_bytes, 4);
        assert!(!list[0].has_record);
        assert_eq!(list[0].kind, Kind::Unknown, "no record: kind is unknown");
        assert!(
            list[0].created_at.ends_with('Z') && list[0].created_at.len() == 24,
            "modified time as ISO millis"
        );
    }

    #[test]
    fn one_entry_per_id_across_formats() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), "x_20260101-000000_manual.zip", b"a");
        write(dir.path(), "x_20260101-000000_manual.tar.xz", b"bb");
        let list = list_backups(dir.path());
        assert_eq!(list.len(), 1);
        assert_eq!(
            list[0].format,
            Format::Xz,
            "'.tar.xz' sorts before '.zip', so it is the backup"
        );
    }

    #[test]
    fn record_fills_in_the_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), "x_20260101-000000_scheduled.zip", b"abc");
        let record = r#"{
  "format": 1,
  "id": "x_20260101-000000_scheduled",
  "server": "X",
  "kind": "scheduled",
  "reason": null,
  "createdAt": "2026-01-01T00:00:00.000Z",
  "mode": "live",
  "serverWasRunning": true,
  "consistent": false,
  "sourceBytes": 99,
  "fingerprint": "0123456789012345678901234567890123456789",
  "archiveFormat": "zip",
  "archiveLevel": "max",
  "entries": [{"name": "Saved", "path": "C:\\X\\Saved", "label": "World", "type": "dir", "exclude": []}],
  "sizeBytes": 3,
  "bytesBefore": 99,
  "bytesAfter": 3,
  "durationMs": 5
}"#;
        write(
            dir.path(),
            "x_20260101-000000_scheduled.json",
            record.as_bytes(),
        );
        let list = list_backups(dir.path());
        let b = &list[0];
        assert_eq!(b.kind, Kind::Scheduled);
        assert!(b.has_record);
        assert_eq!(b.created_at, "2026-01-01T00:00:00.000Z");
        assert_eq!(b.level.as_deref(), Some("max"));
        assert_eq!(b.source_bytes, Some(99));
        assert_eq!(b.consistent, Some(false));
        assert_eq!(b.server_was_running, Some(true));
        assert_eq!(b.mode.as_deref(), Some("live"));
        assert_eq!(b.reason, None);
        assert_eq!(b.bytes_after, Some(3));
        assert_eq!(
            b.entries,
            vec![ListedEntry {
                label: Some("World".into()),
                path: Some("C:\\X\\Saved".into())
            }]
        );
        assert_eq!(b.fingerprint.as_deref().map(str::len), Some(40));
    }

    #[test]
    fn a_broken_record_lists_as_unknown() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), "x_20260101-000000_manual.zip", b"abc");
        write(dir.path(), "x_20260101-000000_manual.json", b"{ not json");
        let list = list_backups(dir.path());
        assert_eq!(list.len(), 1);
        assert!(!list[0].has_record);
        assert_eq!(list[0].kind, Kind::Unknown);
    }

    #[test]
    fn missing_folder_lists_as_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(list_backups(&dir.path().join("nope")).is_empty());
    }
}
