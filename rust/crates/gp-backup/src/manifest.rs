//! The JSON written inside each archive (`gp-backup.json`) and the record written beside it (`<id>.json`).
//! Key names and order are the Node app's (backupService.js, `createBackup` and `recompressBackup`), so a file made
//! by either side reads on the other. Node writes records with `JSON.stringify(x, null, 2)` and no trailing newline,
//! so [`to_node_json`] does the same.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The name of the manifest inside an archive.
pub const MANIFEST_NAME: &str = "gp-backup.json";

/// The `format` key of both files. Node writes 1; a backup keeps 1 when its archive format changes.
pub const FORMAT_VERSION: u32 = 1;

/// One folder or file of a backup, as the manifest lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestEntry {
    /// The last folder or file name, which is also the top-level name inside the archive.
    pub name: String,
    /// The absolute source path on the PC that made the backup. Restore matches it against the server's folders.
    pub path: String,
    pub label: String,
    /// `dir` or `file`.
    #[serde(rename = "type")]
    pub kind: String,
    pub exclude: Vec<String>,
}

/// The manifest: the keys of `gp-backup.json`, in Node's order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub format: u32,
    pub id: String,
    pub server: String,
    /// `manual`, `scheduled`, `pre-restore` or `pre-update`.
    pub kind: String,
    pub reason: Option<String>,
    /// ISO time in UTC, with milliseconds.
    pub created_at: String,
    /// `stop`, `live` or `offline`.
    pub mode: String,
    pub server_was_running: bool,
    pub consistent: bool,
    pub source_bytes: u64,
    /// SHA-1 hex (40 characters), see `fingerprint`.
    pub fingerprint: String,
    /// `zip`, `zstd` or `xz`.
    pub archive_format: String,
    /// `fast`, `balanced` or `max`.
    pub archive_level: String,
    pub entries: Vec<ManifestEntry>,
}

/// The record beside an archive: the manifest, then the sizes and the duration. Keys this code does not know are kept
/// (in `extra`) and written after the known ones, so a newer Node or a hand edit does not lose them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    #[serde(flatten)]
    pub manifest: Manifest,
    /// The archive's size on disk.
    pub size_bytes: u64,
    /// The source size before compression (the manifest's `sourceBytes`).
    pub bytes_before: u64,
    /// The archive's size, as `size_bytes`.
    pub bytes_after: u64,
    pub duration_ms: u64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// JSON text as Node's `JSON.stringify(value, null, 2)` writes it: two-space indent, no trailing newline.
pub fn to_node_json<T: Serialize>(value: &T) -> serde_json::Result<String> {
    let mut bytes = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"  ");
    let mut serializer = serde_json::Serializer::with_formatter(&mut bytes, formatter);
    value.serialize(&mut serializer)?;
    // Only ASCII punctuation and UTF-8 text go in, so this cannot fail.
    Ok(String::from_utf8(bytes).unwrap_or_default())
}

/// Parse a record. Missing keys are an error, as the record always has all of them when Node or this code wrote it.
pub fn parse_record(text: &str) -> serde_json::Result<Record> {
    serde_json::from_str(text)
}

/// Write a record to `path` through `<path>.tmp` and a rename, so a crash cannot leave half a record.
pub fn write_record(path: &Path, record: &Record) -> io::Result<()> {
    let text = to_node_json(record).map_err(io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text.as_bytes())?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn sample_entry() -> ManifestEntry {
        ManifestEntry {
            name: "Saved".into(),
            path: "C:\\Servers\\Fake\\Saved".into(),
            label: "World".into(),
            kind: "dir".into(),
            exclude: vec!["Logs".into(), "Crashes".into()],
        }
    }

    fn sample_manifest() -> Manifest {
        Manifest {
            format: FORMAT_VERSION,
            id: "Fake-Backup_20260102-030405_manual".into(),
            server: "Fake Backup".into(),
            kind: "manual".into(),
            reason: None,
            created_at: "2026-01-02T03:04:05.000Z".into(),
            mode: "stop".into(),
            server_was_running: false,
            consistent: true,
            source_bytes: 12,
            fingerprint: "a".repeat(40),
            archive_format: "zip".into(),
            archive_level: "balanced".into(),
            entries: vec![sample_entry()],
        }
    }

    #[test]
    fn manifest_keys_are_in_nodes_order() {
        let text = to_node_json(&sample_manifest()).expect("json");
        let keys: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("  \""))
            .map(|l| l.split('"').nth(1).unwrap_or(""))
            .collect();
        assert_eq!(
            keys,
            [
                "format",
                "id",
                "server",
                "kind",
                "reason",
                "createdAt",
                "mode",
                "serverWasRunning",
                "consistent",
                "sourceBytes",
                "fingerprint",
                "archiveFormat",
                "archiveLevel",
                "entries"
            ]
        );
        assert!(
            text.contains("\"reason\": null"),
            "a missing reason is written as null"
        );
        assert!(text.contains("\"type\": \"dir\""));
        assert!(!text.ends_with('\n'), "no trailing newline, as Node");
    }

    #[test]
    fn entry_keys_are_in_nodes_order() {
        let text = to_node_json(&sample_entry()).expect("json");
        let keys: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("  \""))
            .map(|l| l.split('"').nth(1).unwrap_or(""))
            .collect();
        assert_eq!(keys, ["name", "path", "label", "type", "exclude"]);
        assert!(
            text.contains("\n    \"Logs\""),
            "array items are indented two more spaces"
        );
    }

    #[test]
    fn empty_lists_print_as_node_does() {
        let mut entry = sample_entry();
        entry.exclude.clear();
        let text = to_node_json(&entry).expect("json");
        assert!(text.contains("\"exclude\": []"));
    }

    #[test]
    fn record_keeps_unknown_keys_on_a_round_trip() {
        let record = Record {
            manifest: sample_manifest(),
            size_bytes: 100,
            bytes_before: 12,
            bytes_after: 100,
            duration_ms: 42,
            extra: Map::from_iter([("futureKey".to_string(), Value::from("kept"))]),
        };
        let text = to_node_json(&record).expect("json");
        let back = parse_record(&text).expect("parse");
        assert_eq!(back, record);
        assert!(text.contains("\"futureKey\": \"kept\""));
        let keys: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("  \""))
            .map(|l| l.split('"').nth(1).unwrap_or(""))
            .collect();
        assert_eq!(
            &keys[14..],
            [
                "sizeBytes",
                "bytesBefore",
                "bytesAfter",
                "durationMs",
                "futureKey"
            ]
        );
    }

    #[test]
    fn record_round_trip_is_byte_identical() {
        let text = to_node_json(&Record {
            manifest: sample_manifest(),
            size_bytes: 1,
            bytes_before: 2,
            bytes_after: 1,
            duration_ms: 3,
            extra: Map::new(),
        })
        .expect("json");
        let again = to_node_json(&parse_record(&text).expect("parse")).expect("json");
        assert_eq!(text, again);
    }

    #[test]
    fn write_record_leaves_no_temp_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a_1_manual.json");
        let record = Record {
            manifest: sample_manifest(),
            size_bytes: 1,
            bytes_before: 2,
            bytes_after: 1,
            duration_ms: 3,
            extra: Map::new(),
        };
        write_record(&path, &record).expect("write");
        write_record(&path, &record).expect("overwrite");
        let text = fs::read_to_string(&path).expect("read");
        assert_eq!(parse_record(&text).expect("parse"), record);
        assert!(!dir.path().join("a_1_manual.json.tmp").exists());
    }
}
